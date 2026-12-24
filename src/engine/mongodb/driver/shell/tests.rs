use mongodb::bson::{self, doc, oid::ObjectId};

use super::*;
use crate::{
    db::value::DbValue,
    engine::mongodb::driver::{
        at_cursor, explain_command, format_commands, is_unsafe_command, is_write_command,
        parse_commands,
    },
    studio::checks,
};

fn one(input: &str) -> Result<Document> {
    let mut parsed = parse_commands(input)?;
    ensure!(parsed.len() == 1, "expected a single command");
    parsed.pop().context("missing command")
}

#[test]
fn test_should_keep_mixed_cursor_boundaries_order_and_typed_literals() -> Result<()> {
    let input = r#"// 中文说明
db.getCollection('订单.归档').find(
 { label:'see \'user\'; {db.t.drop()}', _id:ObjectId('6450f43bb5a7e6a7f6a1172c'),
   n:new Long('9007199254740993'), tiny:NumberLong('1'), amount:Decimal128("12.300"),
   created:{$gte:ISODate("2025-01-01T00:00:00Z")}, tag:/^ab\/[xy]/i,
   file:BinData(0,'AAEC'), other:new Date(1700000000000)
 },{sku:1,_id:0})
 .sort({region:1,sku:-1}).skip(1).limit(8);
{"ping":1}
db.orders.deleteMany({});"#;
    let commands = parse_commands(input)?;
    assert_eq!(commands.len(), 3);
    let find = &commands[0];
    assert_eq!(find.get_str("find")?, "订单.归档");
    assert_eq!(
        find.get_document("sort")?.keys().collect::<Vec<_>>(),
        ["region", "sku"]
    );
    let filter = find.get_document("filter")?;
    assert_eq!(filter.get_i64("n")?, 9_007_199_254_740_993);
    assert_eq!(filter.get_i64("tiny")?, 1);
    assert_eq!(filter.get_decimal128("amount")?.to_string(), "12.300");
    assert_eq!(
        filter.get_object_id("_id")?.to_hex(),
        "6450f43bb5a7e6a7f6a1172c"
    );
    assert_eq!(
        filter.get_datetime("other")?.timestamp_millis(),
        1_700_000_000_000
    );
    assert_eq!(filter.get_binary_generic("file")?, &[0, 1, 2]);
    assert!(matches!(
        filter.get("tag"),
        Some(Bson::RegularExpression(_))
    ));
    assert!(!is_write_command(find));
    assert!(is_unsafe_command(&commands[2]) && is_write_command(&commands[2]));
    assert!(at_cursor(input, 4).is_none());
    let cursor = at_cursor(input, input.find("sort").unwrap()).unwrap();
    assert!(!cursor.contains("deleteMany"));
    assert_eq!(one(&cursor)?, *find);
    assert!(explain_command(&cursor, true)?.contains("executionStats"));
    assert_eq!(
        at_cursor(input, input.len()).as_deref(),
        Some("db.orders.deleteMany({});")
    );
    let formatted = format_commands(input)?;
    let roundtrip = parse_commands(&formatted)?;
    for (original, again) in commands.iter().zip(&roundtrip) {
        assert_eq!(bson::to_vec(original)?, bson::to_vec(again)?);
    }
    assert_eq!(commands.len(), roundtrip.len());
    Ok(())
}

#[test]
fn test_should_classify_ops_and_refuse_scripts_or_scope_overrides() -> Result<()> {
    for input in [
        "db.users.updateMany({},{$inc:{points:1}})",
        "db.logs.deleteMany({})",
        "db.logs.dropIndex('at_1')",
        "db.orders.aggregate([{$match:{active:true}},{$out:'archive'}])",
        "db.items.replaceOne({}, {state:'none'})",
        "db.runCommand({drop:'logs'})",
    ] {
        let d = one(input)?;
        assert!(is_write_command(&d) && is_unsafe_command(&d), "{input}");
    }
    for input in [
        "db.c.insertOne({a:'b'})",
        "db.c.updateOne({_id:1},{$set:{a:2}},{upsert:true})",
        "db.c.deleteOne({_id:1})",
        "db.c.createIndex({a:1,b:-1},{unique:true})",
    ] {
        let d = one(input)?;
        assert!(is_write_command(&d) && !is_unsafe_command(&d), "{input}");
    }
    let map_reduce = |out: &str| {
        one(&format!(
            "db.runCommand({{mapReduce:'c', map:'m', reduce:'r', out:{out}}})"
        ))
    };
    assert!(!is_write_command(&map_reduce("{inline:1}")?));
    for out in ["'totals'", "{merge:'totals'}", "{inline:1, replace:'t'}"] {
        let d = map_reduce(out)?;
        assert!(is_write_command(&d) && is_unsafe_command(&d), "{out}");
    }
    for input in [
        "db.users.find({x:1,x:2})",
        "db.c.find().limit(1).limit(2)",
        "db.c.find().map(x => x.n)",
        "db.c.findOne().sort({a:1})",
        "db.c.find().limit('many')",
        "db.c.find({x:NumberLong(34)})",
        "db.c.updateOne({}, {a:1})",
        "db.c.updateOne({},{$set:{n:1}},{multi:true})",
        "db.c.deleteOne({x:1},{q:{}})",
        "db.c.aggregate([{$match:{}}],{pipeline:[]})",
        "db.c.drop() || db.c.find()",
        "db.c.find({x:load('script.js')})",
        "db.c.deleteMany()",
        "db.c.find({x: new Date()})",
        "db.c.find({x:/a/g})",
        "db.c.find({x:/oops})",
        "db.c.find({a:1}); /* unterminated",
        "db.c.find({a:'é})",
        "db.c.find({a:123456789123456789123456789})",
    ] {
        assert!(parse_commands(input).is_err(), "{input}");
    }
    assert!(parse_commands(&format!("db.c.find({}0{})", "[".repeat(60), "]".repeat(60))).is_err());
    assert!(parse_commands(&"db.c.find();".repeat(MAX_STATEMENTS + 1)).is_err());
    let indexed = one("db.orders.createIndex({region:1,number:-1})")?;
    assert_eq!(
        indexed.get_array("indexes")?[0]
            .as_document()
            .unwrap()
            .get_str("name")?,
        "region_1_number_-1"
    );
    assert_eq!(
        one("db.orders.find({\"status\":\"paid\"})")?
            .get_document("filter")?
            .get_str("status")?,
        "paid"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_STUDIO_URI for disposable MongoDB"]
async fn test_should_execute_live_mongosh_shorthand_and_preserve_bson() -> Result<()> {
    let db = checks::temporary().await?;
    let name = format!("tabula_shell_{}", ObjectId::new().to_hex());
    let coll = db
        .driver
        .mongo_database()
        .context("not MongoDB")?
        .collection::<Document>(&name);
    let script = |s: &str| s.replace("db.orders.", &format!("db.{name}."));
    let result = async {
        db.driver
            .execute_sql(&script(
                r#"
            db.orders.insertMany([
              {_id:1, region:'上海', sku:'SKU-1', n:NumberLong('12'), price:Decimal128('1.25')},
              {_id:2, region:'杭州', sku:'SKU-2', n:8},
              {_id:3, region:'杭州', sku:'SKU-3', n:9}
            ]);
            db.orders.createIndex({region:1,n:-1},{name:'region_n'});
        "#,
            ))
            .await?;
        let first = coll
            .find_one(doc! {"_id":1})
            .await?
            .context("insert failed")?;
        assert_eq!(first.get_i64("n")?, 12);
        assert_eq!(first.get_decimal128("price")?.to_string(), "1.25");
        let rows = db
            .rows(&script(
                "db.orders.find({sku:/^sku-/i},{_id:0,sku:1}).sort({n:-1}).skip(1).limit(1)",
            ))
            .await?;
        assert_eq!(
            rows.rows.as_slice(),
            [vec![DbValue::Text("SKU-3".to_owned())]]
        );
        for (s, n) in [
            ("db.orders.countDocuments({region:'杭州'})", 2),
            (
                "db.orders.countDocuments({region:'杭州'},{skip:1,limit:1})",
                1,
            ),
            ("db.orders.countDocuments({region:'不存在'})", 0),
            (
                "db.orders.aggregate([{$match:{region:'杭州'}},{$count:'n'}])",
                2,
            ),
        ] {
            assert_eq!(
                db.rows(&script(s)).await?.rows.as_slice(),
                [vec![DbValue::Int(n)]]
            );
        }
        db.driver
            .execute_sql(&script(
                "db.orders.updateOne({_id:2},{$inc:{n:4}});db.orders.deleteOne({_id:3});",
            ))
            .await?;
        let second = coll.find_one(doc! {"_id":2}).await?.context("lost row")?;
        assert_eq!(second.get_i32("n")?, 12);
        assert_eq!(coll.count_documents(doc! {}).await?, 2);
        assert_eq!(
            db.rows(&script("db.orders.getIndexes()")).await?.rows.len(),
            2
        );
        db.rows(&script("db.orders.dropIndex('region_n')")).await?;
        assert_eq!(
            db.rows(&script("db.orders.getIndexes()")).await?.rows.len(),
            1
        );
        Ok::<(), anyhow::Error>(())
    }
    .await;
    coll.drop().await?;
    result
}

#[test]
fn test_should_target_diagnostics_at_the_failed_statement_in_utf8() {
    for (query, bad) in [
        ("// 中文\ndb.items.find(\n  { key: @ }\n);", "{ key: @ }"),
        (
            "{\"ping\":1}\n{\"find\":\"订单\",\n\"limit\": }\n",
            "\"limit\": }",
        ),
        ("db.items.find();\ndb.items.bad(x)\n", "db.items.bad(x)"),
    ] {
        let (range, _) = syntax_warning(query).unwrap();
        assert_eq!(query.get(range), Some(bad));
    }
    assert!(syntax_warning("db.orders.find()").is_none());
}
