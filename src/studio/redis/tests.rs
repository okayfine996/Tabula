use std::time::Duration;

use super::*;
use crate::db::value::DbValue;

pub(super) fn suffix() -> String {
    format!(
        "tabula:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}
pub(super) async fn server() -> Result<Source> {
    let db = crate::studio::checks::temporary().await?;
    ensure!(db.kind == crate::config::connection::DatabaseKind::Redis);
    Ok(db)
}
#[test]
fn cli_rendering_and_hex_values() -> Result<()> {
    for text in ["", "中文\"'", "#hi", "sp ace", "a\\b", " x\n\t\0", "🎁"] {
        let command = format!("SET value {}", quoted(text.as_bytes()));
        let parsed = crate::engine::redis::driver::parse_commands(&command)?;
        assert_eq!(parsed[0][2], text);
    }
    assert_eq!(decode("0x 01 02 FF", true)?, [1, 2, 255]);
    assert!(decode("1", true).is_err());
    assert!(decode("xv", true).is_err());
    assert!(Change::prepare("x", None, Op::Delete, "", "", false).is_err());
    Ok(())
}
#[tokio::test]
#[ignore = "requires TABULA_TEST_STUDIO_URI for disposable Redis"]
async fn live_redis_typed_edits_and_expiration() -> Result<()> {
    let db = server().await?;
    let prefix = suffix();
    let token = CancellationToken::new();
    let name = |kind: &str| format!("{prefix}:{kind}");
    let run = async {
        for (kind, op, field, value) in [
            ("string", Op::Set, "", "00 ff 10"),
            ("hash", Op::HashSet, "member", "00 ff 17"),
            ("set", Op::SetAdd, "", "aa 12"),
            ("zset", Op::ZAdd, "18.1", "00 ff 1e"),
            ("list", Op::Append, "", "00 ff 11"),
            ("stream", Op::StreamAdd, "data", "hello"),
        ] {
            let key = name(kind);
            let proposal = Change::prepare(&key, None, op, field, value, kind != "stream")?;
            assert!(proposal.apply(&db, true).await.is_err());
            proposal.apply(&db, false).await?;
            ensure!(
                proposal.apply(&db, false).await.is_err(),
                "existing key overwritten"
            );
            let page = load(&db, key.clone(), 0, &token).await?;
            ensure!(
                page.kind == kind && page.rows.rows.len() == 1,
                "missing page for {kind}"
            );
            if kind != "stream" {
                ensure!(
                    page.rows.rows[0].contains(&DbValue::Bytes(decode(value, true)?)),
                    "missing binary value {kind}"
                )
            }
            let expire = Change::prepare(&key, page.version, Op::Expire, "120", "", false)?;
            expire.apply(&db, false).await?;
            ensure!(
                expire.apply(&db, false).await.is_err(),
                "changed expiration ignored"
            );
            let page = load(&db, key.clone(), 0, &token).await?;
            let stamp = page.version.unwrap();
            assert!(stamp.ttl > 105_000);
            tokio::time::sleep(Duration::from_millis(14)).await;
            let persist = Change::prepare(&key, Some(stamp), Op::Persist, "", "", false)?;
            persist.apply(&db, false).await?;
            assert_eq!(load(&db, key, 0, &token).await?.version.unwrap().ttl, -1);
        }
        let result = scan(&db, &format!("{prefix}:*"), Cursor::default(), &token).await?;
        assert_eq!(result.items.len(), 6);
        let key = name("string");
        let current = load(&db, key.clone(), 0, &token).await?;
        let stale = Change::prepare(&key, current.version, Op::Set, "", "stale", false)?;
        db.driver.execute_sql(&format!("SET {key} changed")).await?;
        assert!(stale.apply(&db, false).await.is_err());
        let get = load(&db, key.clone(), 0, &token).await?;
        ensure!(get.rows.rows[0][2] == DbValue::Text("changed".into()));
        let edit = Change::prepare(&key, get.version, Op::Set, "", "modified", false)?;
        edit.apply(&db, false).await?;
        let stamp = load(&db, key.clone(), 0, &token).await?.version;
        let occupied = Change::prepare(&key, stamp.clone(), Op::Rename, &name("hash"), "", false)?;
        assert!(occupied.apply(&db, false).await.is_err());
        let rename = Change::prepare(&key, stamp, Op::Rename, &name("renamed"), "", false)?;
        let (_, next) = rename.apply(&db, false).await?;
        let new_key = next.unwrap();
        assert_eq!(new_key, name("renamed"));
        for (kind, op, field, value) in [
            ("set", Op::SetDel, "", "aa 12"),
            ("hash", Op::HashDel, "member", ""),
            ("list", Op::PopBack, "", ""),
            ("zset", Op::ZDel, "", "00 ff 1e"),
        ] {
            let key = name(kind);
            let stamp = load(&db, key.clone(), 0, &token).await?.version;
            let change = Change::prepare(&key, stamp, op, field, value, op.binary_input())?;
            let (_, next) = change.apply(&db, false).await?;
            assert_eq!(next, None, "{kind} must be deselected");
            assert!(load(&db, key, 0, &token).await.is_err());
        }
        let stamp = load(&db, new_key.clone(), 0, &token).await?.version;
        Change::prepare(&new_key, stamp, Op::Delete, "", "", false)?
            .apply(&db, false)
            .await?;
        ensure!(load(&db, new_key, 0, &token).await.is_err());
        Ok::<_, anyhow::Error>(())
    }
    .await;
    let keys = KINDS
        .into_iter()
        .chain(["renamed"])
        .map(name)
        .collect::<Vec<_>>();
    cmd("DEL")
        .arg(keys)
        .query_async::<()>(&mut driver(&db)?.connection().await?)
        .await?;
    run
}
#[tokio::test]
#[ignore = "requires TABULA_TEST_STUDIO_URI for disposable Redis"]
async fn live_redis_pubsub_roundtrip() -> Result<()> {
    let db = server().await?;
    let key = suffix();
    for glob in [false, true] {
        let cancel = CancellationToken::new();
        let (tx, rx) = async_channel::bounded(12);
        let name = if glob {
            format!("{key}.*")
        } else {
            key.clone()
        };
        let channel = if glob {
            format!("{key}.orders")
        } else {
            key.clone()
        };
        let task = tokio::spawn(subscribe(db.clone(), name, glob, cancel.clone(), tx));
        let receive = || async { tokio::time::timeout(Duration::from_secs(4), rx.recv()).await };
        assert!(matches!(receive().await??, Event::Ready));
        if !glob {
            assert_eq!(
                active_channels(&db, &channel).await?,
                vec![(channel.clone(), 1)]
            )
        }
        assert!(
            publish(&db, &channel, "ignored", false, true)
                .await
                .is_err()
        );
        assert_eq!(publish(&db, &channel, "00 01 ff 32", true, false).await?, 1);
        let Event::Received(message) = receive().await?? else {
            bail!("no message")
        };
        assert_eq!(message.channel, channel);
        assert_eq!(&*message.data, &[0, 1, 255, 50]);
        assert_eq!(message.total, 4);
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(2), task).await???;
        ensure!(
            db.driver.ping().await.is_ok(),
            "pubsub changed the main connection"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_STUDIO_URI for disposable Redis"]
async fn live_redis_backup_restore_and_corruption() -> Result<()> {
    let db = server().await?;
    let mut conn = driver(&db)?.connection().await?;
    let name = suffix();
    let folder = tempfile::tempdir()?;
    let target = folder.path().join("keys.tredis");
    let token = CancellationToken::new();
    let bin = [name.as_bytes(), b":\x00\xff"].concat();
    let keys = vec![
        format!("{name}:text").into_bytes(),
        format!("{name}:hash").into_bytes(),
        format!("{name}:stream").into_bytes(),
        bin,
    ];
    let restore = keys
        .iter()
        .map(|k| [&b"copy:"[..], k.as_slice()].concat())
        .collect::<Vec<_>>();
    pipe()
        .cmd("SET")
        .arg(&keys[0])
        .arg("temporary")
        .arg("PX")
        .arg(120000)
        .cmd("HSET")
        .arg(&keys[1])
        .arg("field")
        .arg("value")
        .cmd("XADD")
        .arg(&keys[2])
        .arg("*")
        .arg("field")
        .arg("测试")
        .cmd("SET")
        .arg(&keys[3])
        .arg(&[0u8, 1, 254, 255][..])
        .query_async::<()>(&mut conn)
        .await?;
    let run = async {
        let report = archive::backup(&db, &format!("{name}:*"), &target, &token).await?;
        ensure!(report.keys == 4 && report.expiring == 1);
        let checked = archive::Snapshot::read(&target, &token)?;
        ensure!(checked.examples.len() == 4);
        ensure!(
            archive::Snapshot::read(&target, &token)?
                .restore(&db, "copy:", true)
                .await
                .is_err()
        );
        let again = archive::Snapshot::read(&target, &token)?;
        let mut bytes = tokio::fs::read(&target).await?;
        bytes[23] ^= 0x7f;
        tokio::fs::write(&target, &bytes).await?;
        ensure!(archive::Snapshot::read(&target, &token).is_err());
        let first = checked.restore(&db, "copy:", false).await?;
        assert_eq!(first.keys, 4);
        for (src, dest) in keys.iter().zip(&restore) {
            let a: Vec<u8> = cmd("DUMP").arg(src).query_async(&mut conn).await?;
            let b: Vec<u8> = cmd("DUMP").arg(dest).query_async(&mut conn).await?;
            ensure!(a == b, "DUMP payload changed in restore");
        }
        let date = |key: &Vec<u8>| {
            let mut c = cmd("PEXPIRETIME");
            c.arg(key);
            c
        };
        ensure!(
            date(&keys[0]).query_async::<i64>(&mut conn).await?
                == date(&restore[0]).query_async::<i64>(&mut conn).await?
        );
        cmd("SET")
            .arg(&restore[0])
            .arg("edited")
            .query_async::<()>(&mut conn)
            .await?;
        let repeated = again.restore(&db, "copy:", false).await?;
        ensure!(repeated.keys == 0 && repeated.skipped == 4);
        ensure!(
            cmd("GET")
                .arg(&restore[0])
                .query_async::<String>(&mut conn)
                .await?
                == "edited"
        );
        token.cancel();
        ensure!(archive::backup(&db, "*", &target, &token).await.is_err());
        ensure!(bytes == tokio::fs::read(target).await?);
        Ok::<_, anyhow::Error>(())
    }
    .await;
    cmd("DEL")
        .arg(keys)
        .arg(restore)
        .query_async::<()>(&mut conn)
        .await?;
    run
}

#[tokio::test]
#[ignore = "requires a disposable standalone Redis"]
async fn live_redis_private_session() -> Result<()> {
    let db = server().await?;
    let key = suffix();
    let run = async {
        let batch = db
            .driver
            .execute_sql(&format!(
                "SET {key} initial\nSELECT 1\nSET {key} second\nGET {key}"
            ))
            .await?;
        assert_eq!(
            batch.last().unwrap().rows[0][0],
            DbValue::Text("second".into())
        );
        db.driver
            .execute_sql(&format!("MULTI\nSET {key} do_not_commit"))
            .await?;
        ensure!(db.driver.execute_sql("PSUBSCRIBE *").await.is_err());
        let value = db.rows(&format!("GET {key}")).await?;
        assert_eq!(value.rows[0][0], DbValue::Text("initial".into()));
        db.driver
            .execute_sql(&format!("MULTI\nSET {key} committed\nEXEC"))
            .await?;
        let value = db.rows(&format!("GET {key}")).await?;
        assert_eq!(value.rows[0][0], DbValue::Text("committed".into()));
        Ok::<_, anyhow::Error>(())
    }
    .await;
    db.driver
        .execute_sql(&format!("DEL {key}\nSELECT 1\nDEL {key}"))
        .await?;
    run
}

pub(super) fn topology_fixture(mode: &str) -> Result<url::Url> {
    ensure!(
        std::env::var("TABULA_TEST_REDIS_TOPOLOGY")? == mode,
        "requires scripts/docker-tests.py --topologies"
    );
    let uri = url::Url::parse(&std::env::var("TABULA_TEST_STUDIO_URI")?)?;
    ensure!(
        uri.scheme() == "redis"
            && uri.host_str() == Some("127.0.0.1")
            && uri.password().is_some_and(|s| s.starts_with("Qa7")),
        "requires disposable Docker fixture"
    );
    Ok(uri)
}

#[tokio::test]
#[ignore = "scripts/docker-tests.py --topologies"]
async fn live_redis_cluster_topology() -> Result<()> {
    topology_fixture("cluster")?;
    let db = server().await?;
    let node_set = driver(&db)?.primaries().await?;
    assert_eq!(node_set.nodes.len(), 3);
    assert_eq!(db.driver.list_databases().await?, ["0"]);
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("cluster.tredis");
    let token = CancellationToken::new();
    let group = suffix();
    let names = (0..350).map(|i| format!("{group}:{i}")).collect::<Vec<_>>();
    let batch = names
        .iter()
        .enumerate()
        .map(|(i, n)| format!("SET {n} order-{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    ensure!(db.driver.execute_sql(&batch).await?.len() == names.len());
    let expected = names.iter().cloned().collect::<BTreeSet<_>>();
    let found = db
        .driver
        .list_tables("0")
        .await?
        .into_iter()
        .collect::<BTreeSet<_>>();
    assert_eq!(found, expected);
    let mut seen = BTreeSet::new();
    let mut cursor = Cursor::default();
    let mut visited = BTreeSet::new();
    let mut pages = 0;
    for node in &node_set.nodes {
        let mut conn = node.connection.clone();
        let count: u64 = cmd("DBSIZE").query_async(&mut conn).await?;
        assert!(count > 40 && count < 200);
    }
    loop {
        let page = scan(&db, &format!("{group}:*"), cursor, &token).await?;
        cursor = page.cursor;
        for (name, kind) in page.items {
            assert_eq!(&kind, "string");
            seen.insert(name);
        }
        pages += 1;
        if cursor == Cursor::default() {
            break;
        }
        ensure!(pages <= 20);
    }
    assert_eq!(seen, expected);
    let usage = diagnostics::large_keys(&db, &format!("{group}:*"), None, &token).await?;
    assert!(usage.complete());
    assert_eq!(usage.node_count(), 3);
    assert_eq!(usage.sampled, names.len() as u64);
    assert_eq!(usage.keys.len(), 100);
    assert!(
        usage
            .keys
            .iter()
            .all(|item| item.kind == "string" && item.bytes > 0)
    );
    for (i, key) in names.iter().enumerate().step_by(16) {
        let page = load(&db, key.clone(), 0, &token).await?;
        assert_eq!(page.rows.rows[0][2], DbValue::Text(format!("order-{i}")));
        let name = format!("edited-{i}");
        Change::prepare(key, page.version, Op::Set, "", &name, false)?
            .apply(&db, false)
            .await?;
        let tuple = db.rows(&format!("GET {key}")).await?;
        assert_eq!(tuple.rows[0][0], DbValue::Text(name));
        let info = node_set
            .for_key(key.as_bytes())
            .client
            .get_connection_info();
        visited.insert(info.addr().to_string());
    }
    assert_eq!(visited.len(), 3);
    let report = archive::backup(&db, &format!("{group}:*"), &path, &token).await?;
    assert_eq!(report.keys, names.len());
    let contents = archive::Snapshot::read(&path, &token)?;
    let restored = contents.restore(&db, "restored:", false).await?;
    assert_eq!(restored.keys, names.len());
    for (i, key) in names.iter().enumerate() {
        let result = db.rows(&format!("GET restored:{key}")).await?;
        let want = if i % 16 == 0 {
            format!("edited-{i}")
        } else {
            format!("order-{i}")
        };
        assert_eq!(result.rows[0][0], DbValue::Text(want));
    }
    let pair = format!("{group}:{{qa}}");
    db.driver
        .execute_sql(&format!("SET {pair}:1 ok\nRENAME {pair}:1 {pair}:2"))
        .await?;
    assert_eq!(
        db.rows(&format!("GET {pair}:2")).await?.rows[0][0],
        DbValue::Text("ok".into())
    );
    Ok(())
}

#[tokio::test]
#[ignore = "initiates a controlled failover only on scripts/docker-tests.py --topologies"]
async fn live_redis_sentinel_topology() -> Result<()> {
    let mut url = topology_fixture("sentinel")?;
    ensure!(
        url.query_pairs()
            .any(|(k, v)| k == "sentinel" && v == "tabula")
    );
    let db = server().await?;
    let name = suffix();
    let before = driver(&db)?.primaries().await?;
    url.set_query(None);
    let mut sentinel = ::redis::Client::open(url.as_str())?
        .get_multiplexed_async_connection()
        .await?;
    let mut master = before.primary().connection.clone();
    db.driver.execute_sql(&format!("SET {name} ready")).await?;
    let replicas: i64 = cmd("WAIT")
        .arg(1)
        .arg(5000)
        .query_async(&mut master)
        .await?;
    ensure!(replicas > 0, "replication was not established");
    cmd("SENTINEL")
        .arg("FAILOVER")
        .arg("tabula")
        .query_async::<()>(&mut sentinel)
        .await?;
    let end = tokio::time::Instant::now() + Duration::from_secs(35);
    loop {
        tokio::time::sleep(Duration::from_millis(280)).await;
        if let Ok(after) = driver(&db)?.primaries().await
            && after.primary().client.get_connection_info().addr()
                != before.primary().client.get_connection_info().addr()
        {
            break;
        }
        ensure!(
            tokio::time::Instant::now() < end,
            "sentinel did not promote the replica"
        );
    }
    let page = load(&db, name.clone(), 0, &CancellationToken::new()).await?;
    assert_eq!(page.rows.rows[0][2], DbValue::Text("ready".into()));
    Change::prepare(&name, page.version, Op::Set, "", "promoted", false)?
        .apply(&db, false)
        .await?;
    assert_eq!(
        db.rows(&format!("GET {name}")).await?.rows[0][0],
        DbValue::Text("promoted".into())
    );
    Ok(())
}

#[test]
fn test_should_bound_structured_key_arguments_and_reject_type_confusion() -> Result<()> {
    for (op, arg, value) in [
        (Op::GeoAdd, "NaN,34", "store"),
        (Op::GeoAdd, "116.4,89", "store"),
        (Op::BitSet, "268435456", "1"),
        (Op::BitSet, "8", "10"),
        (Op::JsonSet, "$.nested", "[]"),
        (Op::JsonSet, "$", "{"),
        (Op::StreamAck, "team", "3-2"),
    ] {
        assert!(Change::prepare("fresh", None, op, arg, value, false).is_err());
    }
    assert!(Change::prepare("bits", None, Op::BitSet, "0", "1", true).is_err());
    assert_eq!(
        Change::prepare("bits", None, Op::BitSet, "17", "1", false)?.preview(),
        "SETBIT bits 17 1"
    );
    assert_eq!(
        Change::prepare("shops", None, Op::GeoAdd, "121.5， 31.1", "华东 1", false)?.preview(),
        r#"GEOADD shops 121.5 31.1 "华东 1""#
    );
    assert_eq!(
        Change::prepare("profile", None, Op::JsonSet, "$", "{}", false)?.preview(),
        "JSON.SET profile $ {} NX"
    );
    assert!(
        Op::StreamAck
            .arguments("s", "group", "abc", false, false)
            .is_err()
    );
    assert!(Op::JsonDel.arguments("j", "$", "", false, false).is_err());
    Ok(())
}

async fn change(db: &Source, key: &str, op: Op, arg: &str, value: &str) -> Result<()> {
    let page = load(db, key.to_owned(), 0, &CancellationToken::new()).await?;
    let plan = Change::prepare(key, page.version, op, arg, value, false)?;
    ensure!(plan.apply(db, true).await.is_err());
    plan.apply(db, false).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_STUDIO_URI for disposable Redis"]
async fn test_should_edit_live_bitmaps_sketches_geo_and_groups() -> Result<()> {
    let db = server().await?;
    let token = CancellationToken::new();
    let tag = suffix();
    let name = |part: &str| format!("{tag}:{part}");
    let [bits, hll, geo, stream] = ["bits", "hll", "geo", "stream"].map(name);
    let run = async {
        for (key, op, field, value) in [
            (&bits, Op::BitSet, "4", "1"),
            (&hll, Op::PfAdd, "", "visitor A"),
            (&geo, Op::GeoAdd, "121.47,31.23", "上海"),
            (&stream, Op::StreamAdd, "kind", "sale"),
        ] {
            let create = Change::prepare(key, None, op, field, value, false)?;
            assert!(create.apply(&db, true).await.is_err());
            create.apply(&db, false).await?;
            ensure!(create.apply(&db, false).await.is_err());
            change(&db, key, Op::Expire, "300", "").await?;
        }
        let Detail::Bits {
            data, length, ones, ..
        } = Inspect::Bits(0).read(&db, &bits, &token).await?
        else {
            bail!("missing bitmap")
        };
        assert_eq!((data, length, ones), (vec![8], 8, 1));
        change(&db, &bits, Op::BitSet, "145", "1").await?;
        let Detail::Bits {
            start,
            length,
            ones,
            data,
        } = Inspect::Bits(145).read(&db, &bits, &token).await?
        else {
            bail!("no next bitmap page")
        };
        assert_eq!((start, length, ones, data), (128, 152, 2, vec![0, 0, 64]));
        let before = load(&db, hll.clone(), 0, &token).await?;
        let next = Change::prepare(&hll, before.version, Op::PfAdd, "", "visitor B", false)?;
        assert!(matches!(
            Inspect::Cardinality.read(&db, &hll, &token).await?,
            Detail::Cardinality(1)
        ));
        next.apply(&db, false).await?;
        change(&db, &hll, Op::PfAdd, "", "visitor A").await?;
        assert!(matches!(
            Inspect::Cardinality.read(&db, &hll, &token).await?,
            Detail::Cardinality(2)
        ));
        change(&db, &geo, Op::GeoAdd, "116.4,39.9", "北京").await?;
        let Detail::Geo { items, total, .. } =
            Inspect::Locations(0).read(&db, &geo, &token).await?
        else {
            bail!("no locations")
        };
        assert_eq!((items.len(), total), (2, 2));
        let Detail::Geo { items, .. } = (Inspect::Nearby {
            center: "121.47,31.23".into(),
            radius: "2".into(),
        })
        .read(&db, &geo, &token)
        .await?
        else {
            bail!("no nearby")
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].member, "上海".as_bytes());
        ensure!(items[0].distance.is_some_and(|km| km < 0.1));
        change(&db, &stream, Op::GroupCreate, "sales", "0-0").await?;
        change(&db, &stream, Op::ConsumerCreate, "sales", "worker").await?;
        db.rows(&format!(
            "XREADGROUP GROUP sales worker COUNT 1 STREAMS {stream} >"
        ))
        .await?;
        let Detail::Groups(state) = Inspect::Groups(None).read(&db, &stream, &token).await? else {
            bail!("no groups")
        };
        assert_eq!(state.consumers.len(), 1);
        assert_eq!(state.pending.len(), 1);
        assert_eq!(state.pending[0].consumer, "worker");
        change(&db, &stream, Op::StreamAck, "sales", &state.pending[0].id).await?;
        change(&db, &stream, Op::ConsumerDrop, "sales", "worker").await?;
        change(&db, &stream, Op::GroupSetId, "sales", "$").await?;
        change(&db, &stream, Op::GroupDrop, "sales", "").await?;
        let Detail::Groups(state) = Inspect::Groups(None).read(&db, &stream, &token).await? else {
            bail!("groups unavailable")
        };
        assert!(state.items.is_empty());
        change(&db, &stream, Op::StreamAdd, "kind", "second").await?;
        change(&db, &stream, Op::StreamTrim, "1", "").await?;
        assert_eq!(load(&db, stream.clone(), 0, &token).await?.total, 1);
        for key in [&bits, &hll, &geo, &stream] {
            ensure!(
                load(&db, key.clone(), 0, &token)
                    .await?
                    .version
                    .unwrap()
                    .ttl
                    > 240_000
            );
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    db.rows(&format!("DEL {bits} {hll} {geo} {stream}")).await?;
    run
}

#[tokio::test]
#[ignore = "requires disposable Redis with RedisJSON"]
async fn test_should_edit_and_inspect_live_redis_json() -> Result<()> {
    let db = server().await?;
    let token = CancellationToken::new();
    let key = format!("{}:json", suffix());
    let run = async {
        let create = Change::prepare(
            &key,
            None,
            Op::JsonSet,
            "$",
            r#"{"profile":{"city":"香港"},"tags":["A"],"active":true}"#,
            false,
        )?;
        create.apply(&db, false).await?;
        let page = load(&db, key.clone(), 0, &token).await?;
        assert_eq!(page.kind, "ReJSON-RL");
        ensure!(matches!(&page.rows.rows[0][2],DbValue::Json(s) if s.contains("香港")));
        let stale = Change::prepare(&key, page.version, Op::JsonSet, "$.active", "false", false)?;
        change(&db, &key, Op::Expire, "120", "").await?;
        assert!(stale.apply(&db, false).await.is_err());
        change(&db, &key, Op::JsonSet, "$.profile.city", r#""苏州""#).await?;
        change(&db, &key, Op::JsonAppend, "$.tags", r#""B""#).await?;
        change(&db, &key, Op::JsonDel, "$.active", "").await?;
        let rejected = change(&db, &key, Op::JsonAppend, "$.profile.city", "1").await;
        ensure!(rejected.is_err(), "non-array append reported success");
        let Detail::Json { pretty, .. } = Inspect::Json("$".into()).read(&db, &key, &token).await?
        else {
            bail!("missing JSON")
        };
        let actual: serde_json::Value = serde_json::from_str(&pretty)?;
        assert_eq!(
            actual,
            serde_json::json!({"profile":{"city":"苏州"},"tags":["A","B"]})
        );
        let Detail::Json { edit, .. } = Inspect::Json("$.profile.city".into())
            .read(&db, &key, &token)
            .await?
        else {
            bail!("missing path")
        };
        assert_eq!(edit.as_deref(), Some(r#""苏州""#));
        ensure!(
            load(&db, key.clone(), 0, &token)
                .await?
                .version
                .unwrap()
                .ttl
                > 90_000
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    db.rows(&format!("DEL {key}")).await?;
    run
}
