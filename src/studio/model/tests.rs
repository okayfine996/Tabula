use std::sync::Arc;

use super::*;
use crate::{
    engine::sqlite::driver::SqliteDriver,
    studio::{
        checks::named,
        graphics::{FileKind, render_graphic},
        listed_name,
    },
};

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
    let regenerated = read.script(&db.kind)?.sql;
    let pets = read.save_page(None, "Pets".into(), vec![listed_name(&db.kind, "pets")])?;
    let full = read.save_page(None, "Ownership".into(), read.table_names())?;
    read.move_item(
        Some(pets),
        DiagramItem::Table(1),
        Position { x: 340., y: 200. },
    )?;
    read.arrange(Some(full))?;
    read.validate()?;
    assert!(read.diagram(read.pages.get(pets)).edges.is_empty());
    assert_eq!(read.diagram(read.pages.get(full)).edges.len(), 2);
    assert_eq!(read.script(&db.kind)?.sql, regenerated);
    assert!(
        read.entities[1]
            .table
            .indexes
            .iter()
            .any(|i| i.name == "idx_owner")
    );
    db.driver
        .execute_sql(&named(
            &db.kind,
            "INSERT INTO owners VALUES(4,1,'Ada');INSERT INTO pets(id,tenant,owner_id) VALUES \
             (1,4,1)",
        ))
        .await?;
    assert!(
        db.driver
            .execute_sql(&named(
                &db.kind,
                "INSERT INTO pets(id,tenant,owner_id) VALUES (2,6,7)",
            ))
            .await
            .is_err()
    );
    db.driver
        .execute_sql(&named(
            &db.kind,
            "DELETE FROM owners WHERE tenant=4 AND id=1",
        ))
        .await?;
    ensure!(
        db.driver.count_rows("pets", None).await? == 0,
        "cascade missing"
    );
    let partial = Document::reverse_selected(
        &db,
        "partial".into(),
        vec![listed_name(&db.kind, "pets"); 2],
        &CancellationToken::new(),
    )
    .await?;
    ensure!(partial.entities.len() == 1);
    let partial_script = partial.script(&db.kind)?;
    ensure!(
        !partial_script.sql.contains("REFERENCES")
            && partial_script.warnings.iter().any(|w| w.contains("owners"))
    );
    let rebuild = read.difference(&db, &partial, false)?;
    ensure!(rebuild.sql.contains("owners") && !rebuild.sql.contains("CREATE TABLE pets"));
    let mut broken = partial;
    broken.missing.insert(listed_name(&db.kind, "owners"));
    ensure!(read.difference(&db, &broken, false).is_err());
    let before = read.clone();
    read.field(
        1,
        None,
        column("nickname".into(), "VARCHAR(18)".into(), false, true),
    )?;
    let diff = read.difference(&db, &before, false)?;
    assert!(diff.sql.contains("ADD") && diff.sql.contains("nickname"));
    db.driver.execute_sql(&diff.sql).await?;
    ensure!(
        db.schema("pets")
            .await?
            .columns
            .iter()
            .any(|c| c.name == "nickname" && c.nullable)
    );
    if db.kind != Db::Sqlite {
        synchronize_relations(&db, &read).await?;
    }
    db.driver
        .execute_sql(&named(&db.kind, "DROP TABLE pets;DROP TABLE owners;"))
        .await?;
    let regenerated = before.script(&db.kind)?;
    db.driver
        .execute_sql(&regenerated.sql)
        .await
        .context("rebuild reversed definition")?;
    db.driver
        .execute_sql(&named(&db.kind, "DROP TABLE pets;DROP TABLE owners;"))
        .await?;
    Ok(())
}

/// Apply a model change that touches keys, indexes, types and new tables, then
/// check what the server enforces and that a second comparison is empty.
async fn synchronize_relations(db: &Source, base: &Document) -> Result<()> {
    let reload = async || {
        Document::reverse(db, "live".to_owned(), &CancellationToken::new())
            .await
            .context("reload model")
    };
    let relation = |name: &str, column: &str, parent: &str, remote: &str| ForeignKeySchema {
        name: name.into(),
        column: column.into(),
        referenced_table: parent.into(),
        referenced_schema: None,
        referenced_column: remote.into(),
        on_update: "NO ACTION".into(),
        on_delete: "RESTRICT".into(),
    };
    let mut model = base.clone();
    let mut toys = empty_table("toys".into());
    toys.columns = vec![
        column("id".into(), "INTEGER".into(), true, false),
        column("tenant".into(), "INTEGER".into(), false, false),
        column("owner_id".into(), "INTEGER".into(), false, false),
        column("maker_id".into(), "INTEGER".into(), false, true),
    ];
    toys.foreign_keys = vec![
        relation("fk_toy_owner", "tenant", "owners", "tenant"),
        relation("fk_toy_owner", "owner_id", "owners", "id"),
        relation("fk_toy_maker", "maker_id", "makers", "id"),
    ];
    let mut makers = empty_table("makers".into());
    makers.columns = vec![column("id".into(), "INTEGER".into(), true, false)];
    // The child comes first, so key ordering has to be handled by the plan.
    model.entities.push(Entity::from_schema(toys));
    model.entities.push(Entity::from_schema(makers));
    let pets = &mut model.entities[1].table;
    for key in &mut pets.foreign_keys {
        key.on_delete = "RESTRICT".into();
    }
    pets.indexes.push(IndexSchema {
        name: "idx_note".into(),
        columns: vec!["note".into()],
        unique: false,
        index_type: "BTREE".into(),
        simple: false,
        partial: false,
    });
    let notes = FieldFilter {
        entities: vec![listed_name(&db.kind, "pets")],
        name: "not*".into(),
        data_type: String::new(),
    };
    let longer = FieldChange::Type("VARCHAR(120)".into());
    ensure!(model.change_fields(&notes, &longer)? == 1);
    let plan = model.difference(db, &reload().await?, false)?;
    ensure!(!plan.sql.contains("DROP TABLE") && !plan.sql.contains("DROP COLUMN"));
    db.driver
        .execute_sql(&plan.sql)
        .await
        .with_context(|| format!("synchronize model\n{}", plan.sql))?;
    let again = model.difference(db, &reload().await?, false)?;
    ensure!(again.sql.is_empty(), "second comparison:\n{}", again.sql);

    let kept = db.schema("pets").await?;
    let note = kept.columns.iter().find(|c| c.name == "note");
    ensure!(
        note.and_then(|c| c.default_value.as_deref())
            .is_some_and(|v| v.contains("ok")),
        "the type change lost the default: {note:?}"
    );
    db.driver
        .execute_sql(&named(
            &db.kind,
            "INSERT INTO owners VALUES(4,1,'Ada');INSERT INTO pets(id,tenant,owner_id) VALUES \
             (1,4,1);INSERT INTO makers VALUES(9);INSERT INTO toys VALUES(1,4,1,9)",
        ))
        .await?;
    for (sql, reason) in [
        ("INSERT INTO toys VALUES(2,4,8,9)", "composite key"),
        ("INSERT INTO toys VALUES(3,4,1,7)", "second key"),
        ("DELETE FROM owners WHERE tenant=4", "replaced delete rule"),
    ] {
        let sql = named(&db.kind, sql);
        ensure!(db.driver.execute_sql(&sql).await.is_err(), "{reason}");
    }

    let cleanup = base.difference(db, &reload().await?, true)?;
    db.driver
        .execute_sql(&cleanup.sql)
        .await
        .with_context(|| format!("remove extra objects\n{}", cleanup.sql))?;
    ensure!(base.difference(db, &reload().await?, true)?.sql.is_empty());
    ensure!(
        !db.driver
            .list_tables(&db.namespace)
            .await?
            .contains(&listed_name(&db.kind, "toys"))
    );
    Ok(())
}

#[test]
fn test_should_compare_types_by_meaning_when_planning() -> Result<()> {
    let mut model = Document::blank("types".into(), Db::Postgres);
    let mut table = empty_table("t".into());
    table.columns = vec![
        column("id".into(), "int4".into(), true, false),
        column("name".into(), "varchar(18)".into(), false, true),
        column("price".into(), "decimal(10, 2)".into(), false, true),
    ];
    model.entities.push(Entity::from_schema(table));
    let mut live = model.entities[0].table.clone();
    for (field, ty) in
        live.columns
            .iter_mut()
            .zip(["integer", "character varying(18)", "numeric(10,2)"])
    {
        field.data_type = ty.into();
    }
    assert!(
        model
            .sync_plan(&[live.clone()], &Db::Postgres, "public", false)?
            .sql
            .is_empty()
    );
    live.columns[1].data_type = "character varying(19)".into();
    assert_eq!(
        model
            .sync_plan(&[live], &Db::Postgres, "public", false)?
            .sql,
        "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"name\" TYPE varchar(18) USING \
         \"name\"::varchar(18);\n"
    );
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

/// A table drawn from scratch, without an engine's own options, can be created and read back.
#[tokio::test]
#[ignore = "requires an empty disposable server from scripts/docker-tests.py"]
async fn live_model_table_from_scratch() -> Result<()> {
    let db = crate::studio::checks::scratch("TABULA_TEST_STUDIO_URI").await?;
    let sql = "CREATE TABLE qa_drawn (id BIGINT NOT NULL PRIMARY KEY, title VARCHAR(90) NOT NULL, \
               price INTEGER)";
    let model = Document::parse_sql("drawn".into(), Db::Postgres, sql)?;
    let script = model.script(&db.kind)?.sql;
    db.driver.execute_sql(&script).await?;
    let schema = db.schema("qa_drawn").await?;
    let nullable = |name: &str| {
        schema
            .columns
            .iter()
            .find(|column| column.name == name)
            .map(|column| column.nullable)
    };
    assert_eq!(nullable("id"), Some(false), "{script}");
    assert_eq!(nullable("title"), Some(false), "{script}");
    assert_eq!(nullable("price"), Some(true), "{script}");
    db.driver
        .execute_sql(&named(&db.kind, "DROP TABLE qa_drawn"))
        .await?;
    Ok(())
}

#[test]
fn test_should_render_notations_notes_promote_and_sync_plan() -> Result<()> {
    let mut model = Document::parse_sql("sales".into(), Db::Postgres, demo_sql())?;
    model.entities[0].color = Some("#0D9488".into());
    model.save_note(
        None,
        None,
        DiagramNote {
            title: "订单规则".into(),
            body: "保留外键约束".into(),
            x: 12.5,
            y: 19.2,
            width: 220.,
            height: 92.,
            color: None,
        },
    )?;
    model.align_to_grid(None, 20.)?;
    assert_eq!(model.entities[0].x % 20., 0.);
    assert_eq!(model.notes[0].x, 20.);
    assert_eq!(model.notes[0].y, 20.);
    model.validate()?;

    for notation in Notation::ALL {
        model.notation = notation;
        let svg = model.drawing().svg();
        assert!(svg.contains("订单规则"));
        assert!(svg.contains("#0D9488"));
        if notation == Notation::Barker {
            assert!(svg.contains("stroke-dasharray"));
        }
        if notation == Notation::Uml {
            assert!(svg.contains("1..*") || svg.contains("0..*"));
        }
    }

    // Invalid hex color must be rejected.
    let mut bad = model.clone();
    bad.entities[0].color = Some("red".into());
    assert!(bad.validate().is_err());

    // Promote conceptual model without PK to Physical.
    let mut conceptual = Document::blank("concept".into(), Db::MariaDb);
    conceptual.level = Level::Conceptual;
    conceptual.entities.push(Entity::from_schema(TableSchema {
        name: "items".into(),
        ddl: String::new(),
        columns: vec![column("title".into(), "TEXT".into(), false, true)],
        foreign_keys: vec![],
        indexes: vec![],
    }));
    conceptual.entities[0].table.columns[0].comment = Some("商品名称".into());
    conceptual.promote_level(Level::Physical);
    assert!(
        conceptual.entities[0]
            .table
            .columns
            .iter()
            .any(|c| c.primary_key)
    );
    let maria_sql = conceptual.script(&Db::MariaDb)?.sql;
    assert!(maria_sql.contains("COMMENT '商品名称'"));

    let pg_sql = conceptual.script(&Db::Postgres)?.sql;
    assert!(pg_sql.contains("COMMENT ON COLUMN"));

    // Bidirectional sync plan emits opt-in DROP only when allow_drop is true.
    let mut live = conceptual.entities[0].table.clone();
    live.columns
        .push(column("legacy".into(), "TEXT".into(), false, true));
    let mut extra_tbl = empty_table("old_logs".into());
    extra_tbl
        .columns
        .push(column("id".into(), "BIGINT".into(), true, false));
    let safe = conceptual.sync_plan(
        &[live.clone(), extra_tbl.clone()],
        &Db::Postgres,
        "public",
        false,
    )?;
    assert!(!safe.sql.contains("DROP "));
    assert!(safe.warnings.iter().any(|w| w.contains("legacy")));
    assert!(safe.warnings.iter().any(|w| w.contains("old_logs")));

    let destructive = conceptual.sync_plan(&[live, extra_tbl], &Db::Postgres, "public", true)?;
    assert!(destructive.sql.contains("DROP COLUMN \"legacy\""));
    assert!(
        destructive
            .sql
            .contains("DROP TABLE \"public\".\"old_logs\"")
    );
    Ok(())
}

#[test]
fn test_should_keep_independent_page_geometry_and_stable_source_ids() -> Result<()> {
    let mut model = Document::parse_sql("shop".into(), Db::Postgres, demo_sql())?;
    let sql = model.script(&Db::Postgres)?.sql;
    let one = model.save_page(None, "Pets".into(), vec!["pets".into()])?;
    let both = model.save_page(None, "Full".into(), model.table_names())?;
    let table = model
        .entities
        .iter()
        .position(|e| e.table.name == "pets")
        .context("pets")?;
    let view = |model: &Document, i| model.diagram(model.pages.get(i));
    let before = view(&model, both).svg();
    assert_eq!(view(&model, one).nodes.first().context("node")?.id, table);
    assert!(view(&model, one).edges.is_empty());
    assert_eq!(view(&model, both).edges.len(), 2);
    model.move_item(
        Some(one),
        DiagramItem::Table(table),
        Position { x: 149., y: 113. },
    )?;
    model.align_to_grid(Some(one), 20.)?;
    let isolated = view(&model, one);
    let node = isolated.nodes.first().context("node")?;
    assert_eq!((node.x, node.y), (140., 120.));
    assert_eq!(before, view(&model, both).svg());
    assert_eq!(model.script(&Db::Postgres)?.sql, sql);
    model.rename(table, "house_pets".into())?;
    model.validate()?;
    assert_eq!(view(&model, one).nodes.first().context("renamed")?.x, 140.);
    model.arrange(Some(one))?;
    assert_ne!(view(&model, one).nodes.first().context("layout")?.x, 140.);
    model.remove_table(table)?;
    assert!(view(&model, one).nodes.is_empty());
    assert!(model.pages.get(one).is_some_and(|p| p.positions.is_empty()));
    model.remove_page(one)?;
    model.validate()?;
    assert_eq!(model.entities.len(), 1);
    Ok(())
}

#[test]
fn test_should_validate_membership_and_move_notes_on_only_their_own_sheet() -> Result<()> {
    let mut model = Document::parse_sql("shop".into(), Db::Postgres, demo_sql())?;
    let single = vec!["pets".to_string()];
    let p = model.save_page(None, "Customers".into(), single.clone())?;
    assert!(model.save_page(None, "Customers".into(), single).is_err());
    assert!(
        model
            .save_page(None, "Other".into(), vec!["absent".into()])
            .is_err()
    );
    assert!(
        model
            .save_page(Some(p), "Bad".into(), vec!["pets".into(), "pets".into()])
            .is_err()
    );
    let note = DiagramNote {
        title: "A & B".into(),
        body: "关联规则".into(),
        x: 20.,
        y: 20.,
        width: 200.,
        height: 86.,
        color: Some("#DCEEF9".into()),
    };
    model.save_note(Some(p), None, note.clone())?;
    model.move_item(Some(p), DiagramItem::Note(0), Position { x: 360., y: 180. })?;
    assert!(model.notes.is_empty());
    let sheet = model.pages.get(p).context("sheet")?;
    assert_eq!(sheet.name, "Customers");
    assert_eq!(sheet.notes.first().context("moved note")?.x, 360.);
    assert!(model.diagram(Some(sheet)).svg().contains("A &amp; B"));
    let mut invalid = note;
    invalid.color = Some("red".into());
    assert!(model.save_note(Some(p), Some(0), invalid).is_err());
    model.remove_note(Some(p), 0)?;
    model.validate()?;
    assert!(
        model
            .move_item(Some(p), DiagramItem::Note(0), Position { x: 0., y: 0. })
            .is_err()
    );
    assert!(
        model
            .move_item(
                Some(p),
                DiagramItem::Table(0),
                Position { x: f32::NAN, y: 0. }
            )
            .is_err()
    );
    let serialized = serde_json::to_vec(&model)?;
    let mut restored = serde_json::from_slice::<Document>(&serialized)?;
    restored.validate()?;
    restored.normalize(Naming::Snake, "app_")?;
    restored.validate()?;
    assert!(
        restored
            .pages
            .first()
            .is_some_and(|p| p.positions.contains_key("app_pets"))
    );
    Ok(())
}

#[test]
fn test_should_render_orthogonal_connectors_and_a_vector_pdf_for_each_diagram() -> Result<()> {
    let mut model = Document::parse_sql("shop".into(), Db::Postgres, demo_sql())?;
    model.routing = Routing::Orthogonal;
    model.save_page(None, "Pets & Friends".into(), vec!["pets".into()])?;
    model.save_page(None, "全部实体".into(), model.table_names())?;
    let drawing = model.drawing();
    let svg = drawing.svg();
    for edge in &drawing.edges {
        let [_, (a, _), (b, _), (_, y)] = edge.points;
        assert_eq!(a, b);
        assert!(svg.contains(&format!("H{a} V{y} H")));
    }
    let pdf = model.print_diagrams()?;
    assert!(pdf.starts_with(b"%PDF-"));
    let text = String::from_utf8_lossy(&pdf);
    assert_eq!(text.matches("/Type /Page\n").count(), 3);
    assert!(text.contains("/Count 3"));
    assert!(text.contains("/Subtype /Form"));
    Ok(())
}

#[test]
fn test_should_wrap_and_escape_note_body_in_vector_output() -> Result<()> {
    let mut model = Document::blank("Memo".into(), Db::Postgres);
    model.save_note(
        None,
        None,
        DiagramNote {
            x: 0.,
            y: 0.,
            width: 240.,
            height: 126.,
            color: None,
            title: "订单说明".into(),
            body: "Each row must reference an existing customer.\n<orders> & 顾客".into(),
        },
    )?;
    let svg = model.drawing().svg();
    let root = roxmltree::Document::parse(&svg)?;
    let labels = root
        .descendants()
        .filter(|el| el.has_tag_name("text"))
        .filter_map(|el| el.text())
        .collect::<Vec<_>>();
    assert_eq!(
        labels,
        [
            "订单说明",
            "Each row must reference an",
            "existing customer.",
            "<orders> & 顾客"
        ]
    );
    Ok(())
}

#[test]
fn test_should_change_matching_fields_across_entities() -> Result<()> {
    let mut model = Document::parse_sql("pets".into(), Db::Postgres, demo_sql())?;
    let every = |name: &str| FieldFilter {
        name: name.into(),
        ..FieldFilter::default()
    };
    assert_eq!(model.matching_fields(&every("*ID")).len(), 3);
    assert_eq!(model.matching_fields(&every("t*n*t")).len(), 2);
    assert_eq!(model.matching_fields(&every("owner")).len(), 0);

    let texts = FieldFilter {
        data_type: "varchar( 90 )".into(),
        ..FieldFilter::default()
    };
    let change = FieldChange::Type("TEXT".into());
    assert_eq!(model.change_fields(&texts, &change)?, 2);
    assert_eq!(model.change_fields(&texts, &change)?, 0);

    // Renaming keeps keys and indexes connected.
    let rename = FieldChange::Rename {
        find: "tenant".into(),
        replace: "org".into(),
    };
    assert_eq!(model.change_fields(&every("tenant"), &rename)?, 2);
    let pets = &model.entities[1].table;
    assert_eq!(pets.foreign_keys[0].column, "org");
    assert_eq!(pets.foreign_keys[0].referenced_column, "org");
    assert_eq!(pets.indexes[0].columns, ["org", "owner_id"]);

    let audit = column("created_at".into(), "TIMESTAMP".into(), false, true);
    let add = FieldChange::Add(audit);
    assert_eq!(model.change_fields(&FieldFilter::default(), &add)?, 2);
    assert_eq!(model.change_fields(&FieldFilter::default(), &add)?, 0);
    assert_eq!(
        model.change_fields(&every("created_*"), &FieldChange::Remove)?,
        2
    );

    // Two fields may not end up with one name, and a failure changes nothing.
    let before = model.entities[1].table.columns.clone();
    let clash = FieldChange::Rename {
        find: "owner_id".into(),
        replace: "org".into(),
    };
    assert!(
        model
            .change_fields(&FieldFilter::default(), &clash)
            .is_err()
    );
    assert_eq!(model.entities[1].table.columns, before);
    Ok(())
}
