use anyhow::ensure;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::studio::redis::load;

#[test]
fn quoted_empty_fields_and_whitespace_are_preserved() -> Result<()> {
    let cmds = parse_commands(
        r#"
    # comment
    SET greeting ""
    SET "a b" "one\ntwo\t\"ok\""
    LPUSH list '' '   ' '\'foo\''
    "#,
    )?;
    assert_eq!(cmds[0], ["SET", "greeting", ""]);
    assert_eq!(cmds[1], ["SET", "a b", "one\ntwo\t\"ok\""]);
    assert_eq!(cmds[2], ["LPUSH", "list", "", "   ", "'foo'"]);
    ensure!(parse_commands("SET a \"closed?").is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_STUDIO_URI pointing to an isolated Redis instance"]
async fn live_redis_odd_set_pages_and_binary_values() -> Result<()> {
    let db = crate::studio::checks::temporary().await?;
    ensure!(db.kind == crate::config::connection::DatabaseKind::Redis);
    let t = format!(
        "tabula_redis_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    );
    let name = |suffix: &str| format!("{t}:{suffix}");
    let page = |key: &str, offset: u64, limit: u32| PageQueryRequest {
        table: name(key),
        schema: None,
        limit,
        offset,
        order_by: vec![],
        where_clause: None,
    };
    let keys = ["set", "hash", "list", "zset", "stream", "str"];
    let values = (0..237).map(|n| format!("m{n}")).collect::<BTreeSet<_>>();
    let command = format!(
        "SADD {} {}",
        name("set"),
        values.iter().cloned().collect::<Vec<_>>().join(" ")
    );
    db.driver.execute_sql(&command).await?;
    let result = async {
        let mut got = BTreeSet::new();
        for p in 0..7 {
            let response = db.driver.query_page(page("set", p * 37, 37)).await?;
            for row in response.rows.iter() {
                if let DbValue::Text(s) = &row[0] {
                    got.insert(s.clone());
                }
            }
        }
        ensure!(
            got == values,
            "SSCAN 返回 {} 个成员，预期 {}",
            got.len(),
            values.len()
        );
        db.driver
            .execute_sql(&format!(
                "HSET {t}:hash a 1 b 2 c 3\nLPUSH {t}:list a b c\nZADD {t}:zset 2 m 3 n\nXADD \
                 {t}:stream * customer 张三 amount 28"
            ))
            .await?;
        for (k, n) in [("hash", 3), ("list", 3), ("zset", 2), ("stream", 1)] {
            ensure!(
                db.driver.query_page(page(k, 0, 10)).await?.rows.len() == n,
                "bad values for {k}"
            );
        }
        db.driver.execute_sql(&format!("SET {t}:str \"\"")).await?;
        ensure!(
            db.driver.query_page(page("str", 0, 1)).await?.rows[0][2]
                == DbValue::Text(String::new())
        );
        db.driver.execute_sql(&format!("SETRANGE {t}:str 4095 A")).await?;
        let row=db.driver.query_page(page("str",0,1)).await?;
        ensure!(matches!(&row.rows[0][2], DbValue::Bytes(bytes) if bytes.len()==4096 && bytes.last()==Some(&b'A')));
        let loaded=load(&db,name("str"),0,&CancellationToken::new()).await?;
        assert_eq!(loaded.size,Some(4096));
        Ok::<_, anyhow::Error>(())
    }
    .await;
    db.driver
        .execute_sql(&format!(
            "DEL {}",
            keys.iter().map(|k| name(k)).collect::<Vec<_>>().join(" ")
        ))
        .await?;
    result
}

#[test]
fn sensitive_batches_are_excluded_from_command_history() {
    for command in [
        "GET abc\nAuth default topsecret",
        "hElLo 3 AUTH user pass",
        "ACL SETUSER abc >123",
        "CONFIG SET masterauth xyz",
        "MIGRATE host 1234 key 0 5000 AUTH password",
    ] {
        assert!(contains_credentials(command));
    }
    assert!(!contains_credentials("SET auth foo\nGET auth"));
}
