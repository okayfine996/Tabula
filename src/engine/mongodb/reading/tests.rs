use std::time::{Duration, Instant};

use super::*;
use crate::{
    config::connection::ConnectionConfig,
    db::{DatabaseDriver, Facts, explain::explain_sql},
};

const ALLOWED: [&str; 14] = [
    "db.t.find({a: {$gt: 1}}, {s: 1}).sort({a: -1}).skip(1).limit(5)",
    r#"{"find": "t", "filter": {"$expr": {"$eq": ["$a", 1]}}}"#,
    "db.t.aggregate([{$match: {a: 1}}, {$group: {_id: '$s', n: {$sum: 1}}}, {$sort: {n: -1}}])",
    "db.t.aggregate([{$lookup: {from: 'u', localField: 'a', foreignField: 'a', as: 'u'}}])",
    "db.t.aggregate([{$lookup: {from: 'u', pipeline: [{$limit: 1}], as: 'u'}}])",
    "db.t.aggregate([{$graphLookup: {from: 'u', startWith: '$a', connectFromField: 'a', \
     connectToField: 'a', as: 'u'}}])",
    "db.t.aggregate([{$unionWith: 'u'}])",
    "db.t.aggregate([{$unionWith: {coll: 'u', pipeline: [{$match: {a: 1}}]}}])",
    "db.t.aggregate([{$facet: {a: [{$count: 'n'}], b: [{$limit: 1}]}}])",
    "db.t.aggregate([{$unwind: '$list'}, {$sortByCount: '$list'}])",
    "db.t.aggregate([{$bucket: {groupBy: '$a', boundaries: [0, 2, 9], default: 'other'}}])",
    "db.t.countDocuments({a: 1})",
    r#"{"count": "t", "query": {"a": 1}}"#,
    r#"{"distinct": "t", "key": "s", "query": {}}"#,
];

const REFUSED: [&str; 40] = [
    // They write.
    "db.t.insertOne({a: 9})",
    "db.t.updateMany({}, {$set: {a: 9}})",
    "db.t.deleteMany({})",
    "db.t.drop()",
    "db.t.createIndex({a: 1})",
    r#"{"findAndModify": "t", "query": {}, "remove": true}"#,
    r#"{"create": "new"}"#,
    "db.t.aggregate([{$out: 'new'}])",
    "db.t.aggregate([{$merge: {into: 'new'}}])",
    "db.t.aggregate([{$match: {}}, {$merge: 'new'}])",
    "db.t.aggregate([{$facet: {a: [{$out: 'new'}]}}])",
    "db.t.aggregate([{$lookup: {from: 'u', pipeline: [{$merge: 'new'}], as: 'u'}}])",
    "db.t.aggregate([{$unionWith: {coll: 'u', pipeline: [{$out: 'new'}]}}])",
    // They run scripts on the server.
    r#"{"mapReduce": "t", "map": "function(){}", "reduce": "function(){}", "out": {"inline": 1}}"#,
    r#"{"eval": "return 1"}"#,
    "db.t.find({$where: 'true'})",
    "db.t.find({$and: [{a: 1}, {$where: 'true'}]})",
    "db.t.find({$expr: {$function: {body: 'function(){return true}', args: [], lang: 'js'}}})",
    "db.t.find({}, {f: {$function: {body: 'function(){return 7}', args: [], lang: 'js'}}})",
    r#"{"count": "t", "query": {"$where": "true"}}"#,
    r#"{"distinct": "t", "key": "a", "query": {"$where": "true"}}"#,
    r#"{"find": "t", "filter": {"a": {"$code": "function(){}"}}}"#,
    "db.t.aggregate([{$group: {_id: 1, x: {$accumulator: {init: 'function(){}'}}}}])",
    "db.t.aggregate([{$lookup: {from: 'u', pipeline: [{$match: {$where: 'true'}}], as: 'u'}}])",
    // They reach another database, accounts or the state of the server.
    r#"{"find": "t", "$db": "admin"}"#,
    "db.system.users.find({})",
    "db.t.aggregate([{$lookup: {from: 'system.js', pipeline: [], as: 'u'}}])",
    "db.t.aggregate([{$lookup: {from: {db: 'admin', coll: 'x'}, pipeline: [], as: 'u'}}])",
    "db.t.aggregate([{$unionWith: {db: 'admin', coll: 'x'}}])",
    r#"{"aggregate": 1, "pipeline": [{"$currentOp": {}}], "cursor": {}}"#,
    "db.t.aggregate([{$collStats: {count: {}}}])",
    "db.t.aggregate([{$changeStream: {}}])",
    r#"{"serverStatus": 1}"#,
    r#"{"usersInfo": 1}"#,
    // Fields that change how a command runs.
    r#"{"find": "t", "tailable": true, "awaitData": true}"#,
    r#"{"aggregate": "t", "pipeline": [], "cursor": {}, "allowDiskUse": true}"#,
    // Not one command.
    "",
    "db.t.find({}); db.t.find({})",
    r#"{"find": ""}"#,
    r#"{"aggregate": "t", "pipeline": [{"$match": {}, "$out": "new"}]}"#,
];

#[test]
fn test_should_only_allow_commands_from_the_list() {
    for command in ALLOWED {
        let checked = Reading.check(command);
        assert!(checked.is_ok(), "{command}: {checked:?}");
        // What the user sees is what runs.
        assert!(checked.is_ok_and(|text| Reading.check(&text).is_ok()));
    }
    for command in REFUSED {
        assert!(Reading.check(command).is_err(), "{command}");
    }
}

#[test]
fn test_should_limit_every_command() -> Result<()> {
    let limit = |command: &str| limited(one(command)?, 50);
    assert_eq!(limit("db.t.find({})")?.get_i64("limit"), Ok(51));
    assert_eq!(limit("db.t.find({}).limit(5)")?.get_i64("limit"), Ok(5));
    assert_eq!(limit("db.t.find({}).limit(900)")?.get_i64("limit"), Ok(51));
    let command = limit("db.t.aggregate([{$limit: 900}])")?;
    let last = command.get_array("pipeline")?.last().cloned();
    assert_eq!(last, Some(doc! {"$limit": 51_i64}.into()));
    Ok(())
}

#[test]
fn test_should_find_nested_fields() {
    let mut fields = BTreeMap::new();
    let document = doc! {"a": 1, "address": {"city": "x"}, "items": [{"sku": 1}, {"other": 2}]};
    collect("", &document, 1, &mut fields);
    collect("", &doc! {"a": "text"}, 1, &mut fields);
    let paths = fields.keys().map(String::as_str).collect::<Vec<_>>();
    assert_eq!(
        paths,
        ["a", "address", "address.city", "items", "items[].sku"]
    );
    assert_eq!((fields["a"].count, fields["a"].kinds.len()), (2, 2));
}

async fn driver(seconds: u16) -> Result<MongoDriver> {
    let uri = std::env::var("TABULA_TEST_STUDIO_URI")?;
    let mut config = ConnectionConfig::from_uri("test", &uri)?;
    config.query_timeout_secs = Some(seconds);
    let password = url::Url::parse(&uri)?.password().map(str::to_owned);
    MongoDriver::connect(&config, password.as_deref(), None, None).await
}

#[tokio::test]
#[ignore = "requires a disposable server from scripts/docker-tests.py"]
async fn live_reading_commands_only_read() -> Result<()> {
    let driver = driver(30).await?;
    let db = driver.db("");
    let (t, u) = (db.collection::<Document>("t"), db.collection("u"));
    for used in [&t, &u] {
        used.drop().await?;
        let documents = (1..=60).map(|n| {
            doc! {"_id": n, "a": n % 4, "s": format!("private {}", n % 3), "in": {"deep": n},
            "list": [n % 2]}
        });
        used.insert_many(documents).await?;
    }
    db.run_command(doc! {"create": "v", "viewOn": "t", "pipeline": []})
        .await?;
    let state = async || {
        let mut names = db.list_collection_names().await?;
        names.sort();
        let sum = doc! {"$group": {"_id": null, "n": {"$sum": "$a"}, "c": {"$sum": 1}}};
        let rows = t.aggregate([sum]).await?.try_collect::<Vec<_>>().await?;
        anyhow::Ok(format!("{names:?} {rows:?}"))
    };
    let before = state().await?;
    for command in ALLOWED {
        let read = driver.read_only_query(command, 50).await;
        ensure!(read.is_ok(), "{command}: {read:?}");
    }
    for command in REFUSED {
        let read = driver.read_only_query(command, 50).await;
        ensure!(read.is_err(), "was not refused: {command}: {read:?}");
    }
    ensure!(state().await? == before, "something was written");

    let read = async |command: &str, limit| driver.read_only_query(command, limit).await;
    let (rows, more) = read("db.t.find({})", 50).await?;
    ensure!(rows.rows.len() == 50 && more);
    let (rows, more) = read("db.t.find({}).limit(3)", 50).await?;
    ensure!(rows.rows.len() == 3 && !more);
    let (rows, more) = read("db.t.aggregate([])", 10).await?;
    ensure!(rows.rows.len() == 10 && more);
    let (rows, more) = read(r#"{"distinct": "t", "key": "s"}"#, 2).await?;
    ensure!(rows.rows.len() == 2 && more && rows.rows[0][0].display() == "private 0");

    let plan = explain_sql(
        &crate::config::connection::DatabaseKind::MongoDb,
        "db.t.find({a: 1})",
        false,
    )?;
    ensure!(read(&plan, 50).await.is_ok(), "{plan}");
    let run = plan.replace("queryPlanner", "executionStats");
    ensure!(read(&run, 50).await.is_err(), "a plan that runs");
    let write = r#"{"explain": {"delete": "t", "deletes": []}, "verbosity": "queryPlanner"}"#;
    ensure!(read(write, 50).await.is_err());

    // To choose an index, the server tries documents and names their values in its error.
    let mail = db.collection::<Document>("mail");
    mail.insert_many((0..300).map(|n| doc! {"a": n, "b": n, "mail": "private@example.com"}))
        .await?;
    db.run_command(doc! {"createIndexes": "mail", "indexes": [
        {"key": {"a": 1}, "name": "a"}, {"key": {"b": 1}, "name": "b"},
    ]})
    .await?;
    let plan = explain_sql(
        &crate::config::connection::DatabaseKind::MongoDb,
        "db.mail.find({a: {$gte: 0}, b: {$gte: 0}, $expr: {$eq: [{$toInt: '$mail'}, 1]}})",
        false,
    )?;
    let error = read(&plan, 50).await.err().context("no error")?;
    let error = format!("{error:#}");
    ensure!(
        error.contains("ConversionFailure") && !error.contains("private"),
        "{error}"
    );

    let Facts::Text(facts) = driver.describe_entry("", "t").await? else {
        bail!("no facts");
    };
    ensure!(facts.contains("约 60 个文档") && facts.contains("\"in.deep\" · Int32 · 60"));
    ensure!(!facts.contains("private"), "a value: {facts}");
    let Facts::Text(view) = driver.describe_entry("", "v").await? else {
        bail!("no view");
    };
    ensure!(view.starts_with("视图"), "{view}");
    ensure!(driver.describe_entry("", "nothing").await? == Facts::Missing);
    db.drop().await?;
    Ok(())
}

/// The server itself ends a query that takes too long.
#[tokio::test]
#[ignore = "requires a disposable server from scripts/docker-tests.py"]
async fn live_reading_commands_do_not_block() -> Result<()> {
    let driver = driver(1).await?;
    let db = driver.db("");
    let many = db.collection::<Document>("many");
    many.drop().await?;
    many.insert_many((0..3_000).map(|n| doc! {"n": n})).await?;
    let started = Instant::now();
    // Each document is compared with every other one.
    let slow = "db.many.aggregate([{$lookup: {from: 'many', let: {n: '$n'}, pipeline: [{$match: \
                {$expr: {$gt: [{$multiply: ['$n', '$$n', 2]}, '$$n']}}}, {$count: 'c'}], as: \
                'y'}}, {$sort: {y: 1}}])";
    let error = driver.read_only_query(slow, 50).await.err();
    let error = error.map(|error| format!("{error:#}")).unwrap_or_default();
    ensure!(
        error.contains("MaxTimeMSExpired") || error.contains("time limit"),
        "{error}"
    );
    ensure!(started.elapsed() < Duration::from_secs(5));

    // A sort that does not fit in memory fails instead of using the disk of the server.
    let large = db.collection::<Document>("large");
    for _ in 0..14 {
        let text = "x".repeat(1_000_000);
        large
            .insert_many((0..10).map(|n| doc! {"n": n, "text": &text}))
            .await?;
    }
    let error = driver
        .read_only_query("db.large.find({}).sort({n: 1}).skip(130)", 50)
        .await
        .err();
    let error = error.map(|error| format!("{error:#}")).unwrap_or_default();
    ensure!(
        error.contains("Sort exceeded memory limit") || error.contains("MaxTimeMS"),
        "{error}"
    );
    // The sample of large documents ends early.
    let Facts::Text(facts) = driver.describe_entry("", "large").await? else {
        bail!("no facts");
    };
    ensure!(facts.contains("来自 17 个文档的抽样"), "{facts}");
    db.drop().await?;
    Ok(())
}
