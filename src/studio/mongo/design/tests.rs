use mongodb::bson::oid::ObjectId;

use super::*;
use crate::studio::checks;

fn index<'a>(name: &'a str, key: &'a str) -> IndexDraft<'a> {
    IndexDraft {
        key,
        label: name,
        ttl: "",
        unique: false,
        sparse: false,
    }
}

fn catalog(view: bool) -> Catalog {
    Catalog {
        name: "invoices".into(),
        indexes: vec![],
        options: doc! {},
        view,
        signature: Arc::new([]),
    }
}

#[test]
fn test_should_validate_designer_commands_before_review() -> Result<()> {
    let mut c = catalog(false);
    for name in ["_id_", "*", ""] {
        assert!(c.create_index(index(name, r#"{"amount":1}"#), "").is_err());
    }
    c.indexes
        .push(Index::try_from(doc! {"name":"_id_","key":{"_id":1}})?);
    assert!(c.alter_index("_id_", IndexAction::Drop).is_err());
    assert!(c.alter_index("missing", IndexAction::Visibility).is_err());
    assert!(
        c.create_index(index("test", r#"{"amount":1}"#), r#"{"name":"other"}"#)
            .is_err()
    );
    assert!(
        c.create_index(
            IndexDraft {
                sparse: true,
                ..index("test", r#"{"x":-1}"#)
            },
            r#"{"partialFilterExpression":{"x":{"$gt":1}}}"#
        )
        .is_err()
    );
    assert!(
        c.create_index(
            IndexDraft {
                ttl: "200",
                ..index("hashed", r#"{"x":"hashed"}"#)
            },
            ""
        )
        .is_err()
    );
    assert!(
        c.create_or_edit_view("v", "invoices", r#"[{"$out":"other"}]"#)
            .is_err()
    );
    assert!(c.create_or_edit_view("invoices", "invoices", "[]").is_err());
    assert!(c.drop_view().is_err());
    assert!(c.validator("{}", "unknown", "error").is_err());
    assert!(
        c.validator(r#"{"$jsonSchema":true}"#, "strict", "error")
            .is_err()
    );
    let view = catalog(true);
    assert!(view.validator("{}", "strict", "error").is_err());
    assert!(view.create_or_edit_view("rename", "source", "[]").is_err());
    assert!(view.create_index(index("ix", r#"{"n":1}"#), "").is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_STUDIO_URI for disposable MongoDB"]
async fn test_should_manage_live_mongo_indexes_validators_and_views() -> Result<()> {
    let db = checks::temporary().await?;
    let client = database(&db)?;
    let name = format!("index_test_{}", ObjectId::new().to_hex());
    let view = format!("v_{name}");
    let coll = client.collection::<Document>(&name);
    let derived = client.collection::<Document>(&view);
    let cancel = CancellationToken::new();
    coll.insert_many([doc! {"n":1}, doc! {"n":2}, doc! {"other":true}])
        .await?;
    let outcome = async {
        let c = Catalog::load(&db,&name,&cancel).await?;
        assert_eq!(c.indexes.len(),1);
        let creation = c.create_index(index("n_positive",r#"{"n":-1}"#),r#"{"partialFilterExpression":{"n":{"$gt":0}}}"#)?;
        assert!(creation.apply(&db,true,&cancel).await.is_err());
        creation.apply(&db,false,&cancel).await?;
        let stale = c.validator("{}","off","warn")?;
        assert!(stale.apply(&db,false,&cancel).await.is_err());
        let c = Catalog::load(&db,&name,&cancel).await?;
        let added = c.indexes.iter().find(|i|i.name=="n_positive").context("missing index")?;
        assert!(added.summary().contains("部分") && added.ttl_capable());
        c.alter_index("n_positive",IndexAction::Visibility)?.apply(&db,false,&cancel).await?;
        let c = Catalog::load(&db,&name,&cancel).await?;
        assert!(c.indexes.iter().any(|i|i.name=="n_positive" && i.hidden()));
        c.alter_index("n_positive",IndexAction::Visibility)?.apply(&db,false,&cancel).await?;
        let c = Catalog::load(&db,&name,&cancel).await?;
        c.alter_index("n_positive",IndexAction::Expiration("3600"))?.apply(&db,false,&cancel).await?;
        let c = Catalog::load(&db,&name,&cancel).await?;
        assert!(c.indexes.iter().any(|i|i.name=="n_positive" && i.spec.contains_key("expireAfterSeconds")));
        c.alter_index("n_positive",IndexAction::Drop)?.apply(&db,false,&cancel).await?;
        let c = Catalog::load(&db,&name,&cancel).await?;
        let rule = r#"{"$jsonSchema":{"bsonType":"object","required":["n"],"properties":{"n":{"bsonType":"int"}}}}"#;
        let invalid = validation_preview(&db,&name,rule,&cancel).await?;
        assert_eq!(invalid.count,1);
        assert!(invalid.json.contains("other"));
        c.validator(rule,"strict","error")?.apply(&db,false,&cancel).await?;
        assert!(coll.insert_one(doc!{"other":"unvalidated"}).await.is_err());
        coll.insert_one(doc!{"n":3}).await?;
        let c = Catalog::load(&db,&name,&cancel).await?;
        assert_eq!(c.options.get_document("validator")?,&parse_document(rule)?);
        let stages = pipeline_json(vec![doc!{"$match":{"n":{"$gte":2}}}])?;
        c.create_or_edit_view(&view,&name,&stages)?.apply(&db,false,&cancel).await?;
        let v = Catalog::load(&db,&view,&cancel).await?;
        assert!(v.view);
        let tables = db.driver.list_tables(&db.namespace).await?;
        assert!(!tables.iter().any(|name|name.starts_with("system.")));
        assert!(!tables.contains(&view));
        assert!(db.driver.list_views(&db.namespace).await?.contains(&view));
        assert_eq!(derived.count_documents(doc!{}).await?,2);
        let drop = v.drop_view()?;
        v.create_or_edit_view(&view,&name,r#"[{"$match":{"n":1}}]"#)?.apply(&db,false,&cancel).await?;
        assert!(drop.apply(&db,false,&cancel).await.is_err());
        assert_eq!(derived.count_documents(doc!{}).await?,1);
        Catalog::load(&db,&view,&cancel).await?.drop_view()?.apply(&db,false,&cancel).await?;
        assert!(Catalog::load(&db,&view,&cancel).await.is_err());
        assert_eq!(coll.count_documents(doc!{}).await?,4);
        Ok::<(),anyhow::Error>(())
    }.await;
    let _ = derived.drop().await;
    coll.drop().await?;
    outcome
}
