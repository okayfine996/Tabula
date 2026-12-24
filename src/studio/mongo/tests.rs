use super::*;
use crate::db::value::DbValue;

fn samples() -> Vec<Document> {
    (0..8).map(|n|doc!{
        "_id":bson::oid::ObjectId::new(),
        "customer":{"city":if n%2==0{"上海"}else{"杭州"},"age":18+n},
        "items":[{"amount":n},{"amount":n+1}],
        "seq":n,"amount":(n as f64)*0.5,
        "stamp":bson::DateTime::from_millis(1780123456000+n as i64),
        "long":2_i64,"big":9007199254740993_i64,
        "price":bson::Decimal128::from_str("2331.300").unwrap(),
        "file":bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes:vec![1,2,0,254]},
        "tag":Bson::Null
    }).collect()
}
use std::str::FromStr;

#[test]
fn editor_preserves_bson_and_counts_document_coverage_once() -> Result<()> {
    let mut profile = Profile::default();
    for d in samples() {
        let copy = parse_document(&editor_json(&d)?)?;
        assert_eq!(bson::to_vec(&copy)?, bson::to_vec(&d)?);
        profile.add(&d)?;
        let tree = tree(&d, &BTreeSet::from(["customer".into()]));
        assert!(!tree.rows.iter().any(|n| n.path == "customer.city"));
        assert!(tree.rows.iter().any(|n| n.path == "items.0.amount"));
    }
    let f = &profile.fields["items[].amount"];
    assert_eq!(f.present, 8);
    assert_eq!(f.counts["Int32"], 16);
    assert_eq!(profile.fields["tag"].nulls, 8);
    Ok(())
}

fn find(name: &str) -> Query {
    let mut query = Query::new(name.to_owned());
    query.criteria = vec![
        Criterion {
            path: "customer.city".into(),
            op: "$eq".into(),
            value: "上海".into(),
            text: true,
        },
        Criterion {
            path: "seq".into(),
            op: "$gte".into(),
            value: "2".into(),
            text: false,
        },
    ];
    query.fields = r#"{"seq":1,"_id":0}"#.into();
    query.sort = r#"{"seq":-1}"#.into();
    query.skip = 1;
    query.limit = 1;
    query
}
#[test]
fn builder_stages_are_ordered_and_read_only() -> Result<()> {
    let mut q = find("people");
    assert!(q.predicate()?.contains_key("$and"));
    let stages = q.to_stages()?;
    assert_eq!(
        stages.iter().map(|s| s.op.as_str()).collect::<Vec<_>>(),
        ["$match", "$sort", "$skip", "$project"]
    );
    q.aggregate = true;
    q.stages = stages;
    q.stages[1].enabled = false;
    assert_eq!(q.command()?.get_array("pipeline")?.len(), 4);
    q.stages.push(Stage {
        op: "$out".into(),
        expression: r#""new""#.into(),
        enabled: true,
    });
    assert!(q.command().is_err());
    assert!(index_command("t", r#"{"a":1,"b":1}"#, "ix", true, false, "30").is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_STUDIO_URI for disposable MongoDB"]
async fn live_mongodb_queries_documents_and_concurrent_changes() -> Result<()> {
    let db = crate::studio::checks::temporary().await?;
    ensure!(db.kind == crate::config::connection::DatabaseKind::MongoDb);
    let name = format!("tabula_builder_{}", bson::oid::ObjectId::new().to_hex());
    let coll = database(&db)?.collection::<Document>(&name);
    let docs = samples();
    coll.insert_many(&docs).await?;
    let outcome = async {
        let cancel = CancellationToken::new();
        let mut q = find(&name);
        let result = db.rows(&q.json()?).await?;
        assert_eq!(result.columns.len(), 1);
        assert_eq!(result.columns[0].name, "seq");
        assert_eq!(result.rows.as_slice(), [vec![DbValue::Int(4)]]);
        q.stages = q.to_stages()?;
        q.aggregate = true;
        let pipeline = db.rows(&q.json()?).await?;
        assert_eq!(pipeline.rows.as_slice(), [vec![DbValue::Int(4)]]);
        q.stages = vec![Stage {
            op: "$group".into(),
            expression: r#"{"_id":"$customer.city","n":{"$sum":1}}"#.into(),
            enabled: true,
        }];
        q.limit = 10;
        let grouped = db.rows(&q.json()?).await?;
        let reduced = db
            .rows(&format!(
                r#"{{"mapReduce":"{name}","map":"function(){{emit(this.customer.city,1)}}","reduce":"function(k,v){{return Array.sum(v)}}","out":{{"inline":1}}}}"#
            ))
            .await?;
        assert_eq!(reduced.rows.len(), grouped.rows.len());
        assert_eq!(reduced.columns[1].name, "value");
        q.stages.push(Stage {
            op: "$limit".into(),
            expression: "1".into(),
            enabled: false,
        });
        q.stages.push(Stage {
            op: "$count".into(),
            expression: r#""cities""#.into(),
            enabled: true,
        });
        let first = sample_pipeline(&db, &name, q.stages_through(0)?, &cancel).await?;
        ensure!(first.count == 2 && !first.more);
        ensure!(q.stages_through(1).is_err());
        let full = sample_pipeline(&db, &name, q.enabled_pipeline()?, &cancel).await?;
        ensure!(full.count == 1 && full.json.contains(r#""cities": 2"#));
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        ensure!(
            sample_pipeline(&db, &name, vec![], &cancelled)
                .await
                .is_err()
        );
        assert_eq!(grouped.rows.len(), 2);
        ensure!(grouped.rows.iter().all(|r| r.contains(&DbValue::Int(4))));
        let profile = analyze(&db, &name, "", 100, &cancel).await?;
        assert_eq!(profile.fields["customer.city"].present, 8);
        let batch = browse(&db, &name, r#"{"amount":{"$gte":1.5}}"#, 0, &cancel).await?;
        ensure!(batch.docs.len() == 5 && !batch.more);
        let old = &docs[0];
        let mut new = old.clone();
        new.insert("added", "here");
        let edit = Mutation::new(&name, Write::Replace, Some(old), &editor_json(&new)?)?;
        assert!(edit.apply(&db, true).await.is_err());
        edit.apply(&db, false).await?;
        ensure!(
            edit.apply(&db, false).await.is_err(),
            "stale write accepted"
        );
        let delete = Mutation::new(&name, Write::Delete, Some(old), "")?;
        ensure!(
            delete.apply(&db, false).await.is_err(),
            "stale delete accepted"
        );
        Mutation::new(&name, Write::Delete, Some(&new), "")?
            .apply(&db, false)
            .await?;
        Mutation::new(&name, Write::Insert, None, &editor_json(old)?)?
            .apply(&db, false)
            .await?;
        let check = coll
            .find_one(doc! {"_id":old.get("_id").unwrap()})
            .await?
            .unwrap();
        ensure!(bson::to_vec(&check)? == bson::to_vec(old)?);
        let mut special = old.clone();
        special.insert("_id", bson::oid::ObjectId::new());
        special.insert("seq", 12345);
        special.insert("customer.city", "单个键");
        coll.insert_one(&special).await?;
        let nested = tree(&special, &BTreeSet::new())
            .rows
            .into_iter()
            .find(|node| node.path == "customer.city")
            .context("missing city")?;
        let nested_edit =
            nested
                .selector
                .prepare(&name, &special, FieldChange::Set(r#""广州""#))?;
        let literal = FieldPath::root("customer.city");
        let literal_edit = literal.prepare(&name, &special, FieldChange::Remove)?;
        ensure!(nested_edit.apply(&db, true).await.is_err());
        nested_edit.apply(&db, false).await?;
        ensure!(literal_edit.apply(&db, false).await.is_err());
        let updated = coll
            .find_one(doc! {"_id":special.get("_id").unwrap()})
            .await?
            .context("lost row")?;
        ensure!(updated.get_str("customer.city")? == "单个键");
        ensure!(updated.get_document("customer")?.get_str("city")? == "广州");
        let stale_type = literal.prepare(&name, &updated, FieldChange::Remove)?;
        coll.update_one(
            doc! {"_id":special.get("_id").unwrap()},
            doc! {"$set":{"seq":12345_i64}},
        )
        .await?;
        ensure!(stale_type.apply(&db, false).await.is_err());
        let updated = coll
            .find_one(doc! {"_id":special.get("_id").unwrap()})
            .await?
            .context("lost row")?;
        ensure!(updated.get_i64("seq")? == 12345);
        let removal = literal.prepare(&name, &updated, FieldChange::Remove)?;
        removal.apply(&db, false).await?;
        let actual = coll
            .find_one_and_delete(doc! {"_id":special.get("_id").unwrap()})
            .await?
            .context("lost updated row")?;
        ensure!(!actual.contains_key("customer.city"));
        ensure!(bson::to_vec(&actual)? == bson::to_vec(&removal.document)?);
        let create = index_command(&name, r#"{"seq":1}"#, "seq_unique", true, false, "")?;
        db.rows(&create).await?;
        let dup = editor_json(&doc! {"insert":&name,"documents":[{"seq":0}]})?;
        ensure!(
            db.driver.execute_sql(&dup).await.is_err(),
            "duplicate write reported as successful"
        );
        ensure!(
            db.rows(&editor_json(&doc! {"listIndexes":&name})?)
                .await?
                .rows
                .len()
                == 2
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    coll.drop().await?;
    outcome
}

#[tokio::test]
async fn malformed_files_do_not_create_imports() -> Result<()> {
    use archive::*;
    let dir = tempfile::tempdir()?;
    let token = CancellationToken::new();
    for (bytes, fmt) in [
        (&[255u8, 255, 255, 255][..], Format::Bson),
        (&b"\x08\x00\x00\x00ab"[..], Format::Bson),
        (&br#"[{"a":1},4]"#[..], Format::Json),
        (&br#"{"a":2} {"a":4"#[..], Format::Lines),
        (&b"not a zip"[..], Format::Archive),
    ] {
        let path = dir.path().join(fmt.file());
        tokio::fs::write(&path, bytes).await?;
        ensure!(Import::preview(&path, fmt, &token).is_err())
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_STUDIO_URI for disposable MongoDB"]
async fn live_mongodb_files_backup_and_restore() -> Result<()> {
    use archive::{Format, Import, export};
    let db = crate::studio::checks::temporary().await?;
    let dir = tempfile::tempdir()?;
    let dbh = database(&db)?;
    let id = format!("test_{}", bson::oid::ObjectId::new().to_hex());
    let a = format!("{id}_a");
    let b = format!("{id}_b");
    let get = |s: &str| dbh.collection::<Document>(s);
    let token = CancellationToken::new();
    let mut documents = samples();
    for i in 8..400 {
        documents.push(doc! {"_id":bson::oid::ObjectId::new(),"seq":i})
    }
    get(&a).insert_many(&documents).await?;
    get(&b).insert_one(doc! {"note":"多集合备份"}).await?;
    let outcome = async {
        db.rows(&index_command(
            &a,
            r#"{"seq":1}"#,
            "seq_unique",
            true,
            false,
            "",
        )?)
        .await?;
        db.rows(&index_command(
            &a,
            r#"{"expireTime":1}"#,
            "ttl",
            false,
            false,
            "60",
        )?)
        .await?;
        for format in Format::ALL {
            let file = dir.path().join(format.file());
            let bundle = format == Format::Archive;
            let names = if bundle {
                vec![a.clone(), b.clone()]
            } else {
                vec![a.clone()]
            };
            let status = export(&db, names, "", format, &file, &token).await?;
            ensure!(status.documents == 400 + u64::from(bundle));
            let plan = Import::preview(&file, format, &token)?;
            ensure!(plan.documents() == status.documents && plan.ttl() == bundle);
            let collision = Import::preview(&file, format, &token)?;
            ensure!(
                collision
                    .restore(&db, if bundle { "" } else { &a }, true, false, false)
                    .await
                    .is_err(),
                "existing data was overwritten"
            );
            // A user can replace the source between preview and restore.
            tokio::fs::write(&file, b"changed after validation").await?;
            let target = format!("{id}_{format:?}");
            let names = plan.targets(&target)?;
            let result = plan.restore(&db, &target, true, false, false).await?;
            ensure!(result.documents == status.documents && result.collections == names);
            let read = get(&names[0])
                .find(doc! {})
                .sort(doc! {"seq":1})
                .await?
                .try_collect::<Vec<_>>()
                .await?;
            ensure!(read.len() == documents.len());
            for (d, r) in documents.iter().zip(&read) {
                ensure!(
                    bson::to_vec(d)? == bson::to_vec(r)?,
                    "{format:?} changed field types or order"
                );
            }
            if bundle {
                let indexes = get(&names[0]).list_index_names().await?;
                ensure!(indexes.contains(&"seq_unique".into()) && !indexes.contains(&"ttl".into()));
                ensure!(!result.notes.is_empty());
                ensure!(get(&names[1]).count_documents(doc! {}).await? == 1);
            }
        }
        let dupfile = dir.path().join("dup.json");
        tokio::fs::write(&dupfile, br#"[{"_id":1},{"_id":1}]"#).await?;
        ensure!(
            Import::preview(&dupfile, Format::Json, &token)?
                .restore(&db, &format!("{id}_dup"), false, false, false)
                .await
                .is_err()
        );
        let list = dbh.list_collection_names().await?;
        ensure!(
            !list
                .iter()
                .any(|n| n.starts_with("tabula_load_") || n == &format!("{id}_dup"))
        );
        let filtered = dir.path().join("filtered.json");
        ensure!(
            export(
                &db,
                vec![a.clone()],
                r#"{"seq":{"$lt":2}}"#,
                Format::Lines,
                &filtered,
                &token
            )
            .await?
            .documents
                == 2
        );
        token.cancel();
        ensure!(
            export(&db, vec![a.clone()], "", Format::Lines, &filtered, &token)
                .await
                .is_err()
        );
        ensure!(
            Import::preview(&filtered, Format::Lines, &CancellationToken::new())?.documents() == 2
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    for name in dbh
        .list_collection_names()
        .await?
        .into_iter()
        .filter(|s| s.starts_with(&id))
    {
        get(&name).drop().await?;
    }
    outcome
}
