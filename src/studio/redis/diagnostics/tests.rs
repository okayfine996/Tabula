//! Disposable Docker tests also verify that MONITOR never takes over the
//! connection manager and that SLOWLOG reads do not clear the server's log.
use tokio::spawn;

use super::*;
use crate::studio::redis::tests::{server, suffix, topology_fixture};

#[test]
fn test_should_never_record_arguments_or_raw_monitor_lines() -> Result<()> {
    let line = r#"1732011229.030315 [10 [::1]:5252] "json.get" "private-marker" "$.pwd""#;
    let item = Capture::parse(line, 2).context("missing sample")?;
    assert_eq!(item.database, 10);
    assert_eq!(item.primary, 2);
    assert_eq!(item.command, "JSON.GET");
    assert!(item.at.ends_with(".030"));
    assert_eq!(item.source, "[::1]:5252");
    assert!(!format!("{item:?}").contains("private-marker"));
    assert!(Capture::parse(r#"1732011229.123456 [0" "AUTH" "bad""#, 1).is_none());
    let auth = Capture::parse(r#"1732011229.123456 [0 lua] "AUTH" "private-marker""#, 1)
        .context("auth")?;
    assert!(!format!("{auth:?}").contains("private-marker"));
    let entry = Value::Array(vec![
        Value::Int(23),
        Value::Int(1732011229),
        Value::Int(128),
        Value::Array(vec![
            Value::BulkString(b"sadd".to_vec()),
            Value::BulkString(b"private-marker".to_vec()),
        ]),
        Value::SimpleString("127.0.0.1".into()),
        Value::SimpleString("private-marker".into()),
        Value::Int(71),
    ]);
    let e = SlowQuery::read(entry, 1)?;
    assert_eq!((e.id, e.micros, e.argc), (23, 128, 71));
    assert_eq!(e.command, "SADD");
    assert!(!format!("{e:?}").contains("private-marker"));
    assert!(SlowQuery::read(Value::Array(vec![]), 1).is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "scripts/docker-tests.py redis redis-json"]
async fn test_should_measure_live_redis_memory_and_capture_metadata() -> Result<()> {
    topology_fixture("standalone")?;
    let db = server().await?;
    let mut conn = driver(&db)?.connection().await?;
    let token = CancellationToken::new();
    let key = suffix();
    let large = format!("{key}:payload");
    let small = format!("{key}:small");
    let client = large.clone();
    let long = vec![b'x'; 128 * 1024];
    let (_, before): (String, String) = cmd("CONFIG")
        .arg("GET")
        .arg("slowlog-log-slower-than")
        .query_async(&mut conn)
        .await?;
    cmd("CONFIG")
        .arg("SET")
        .arg("slowlog-log-slower-than")
        .arg(0)
        .query_async::<()>(&mut conn)
        .await?;
    let (tx, rx) = async_channel::bounded(12);
    let feed = spawn(trace(db.clone(), tx, token.clone()));
    let run = async {
        ensure!(matches!(
            timeout(Duration::from_secs(12), rx.recv()).await??,
            TraceEvent::Ready(1)
        ));
        cmd("SET")
            .arg(&large)
            .arg(&long)
            .arg("EX")
            .arg(90)
            .query_async::<()>(&mut conn)
            .await?;
        cmd("SET")
            .arg(&small)
            .arg("private-marker")
            .query_async::<()>(&mut conn)
            .await?;
        let event = timeout(Duration::from_secs(3), rx.recv()).await??;
        let TraceEvent::Command(item, dropped) = event else {
            bail!("missing SET")
        };
        assert_eq!(dropped, 0);
        assert_eq!(item.database, 0);
        assert_eq!(item.command, "SET");
        assert!(!format!("{item:?}").contains(&client));
        let stats = large_keys(&db, &format!("{key}:*"), None, &token).await?;
        assert!(stats.complete());
        assert_eq!(stats.sampled, 2);
        let top = stats.keys.first().context("missing largest key")?;
        assert_eq!(top.title(), large);
        assert_eq!(top.kind, "string");
        assert_eq!(top.primary, 1);
        assert!(top.bytes >= long.len() as u64 && top.ttl > 0);
        assert!(large_keys(&db, "*", Some(stats), &token).await.is_err());
        let log = slow_log(&db, &token).await?;
        ensure!(
            log.iter()
                .any(|l| l.command == "SET" && l.argc >= 3 && l.primary == 1)
        );
        assert!(!format!("{log:?}").contains("private-marker"));
        let count: u64 = cmd("SLOWLOG").arg("LEN").query_async(&mut conn).await?;
        assert!(count > 0);
        let mut flood = pipe();
        for _ in 0..100 {
            flood.cmd("GET").arg(&small).ignore();
        }
        flood.query_async::<()>(&mut conn).await?;
        timeout(Duration::from_secs(3), async {
            while rx.len() < 12 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    token.cancel();
    let end = timeout(Duration::from_secs(3), feed).await;
    cmd("CONFIG")
        .arg("SET")
        .arg("slowlog-log-slower-than")
        .arg(before)
        .query_async::<()>(&mut conn)
        .await?;
    cmd("DEL")
        .arg(&large)
        .arg(&small)
        .query_async::<()>(&mut conn)
        .await?;
    run?;
    end???;
    ensure!(large_keys(&db, "*", None, &token).await.is_err());
    let pong: String = cmd("PING").query_async(&mut conn).await?;
    assert_eq!(pong, "PONG");
    Ok(())
}
