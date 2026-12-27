use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    time::{Duration, timeout},
};

use super::*;
use crate::{
    config::connection::DatabaseKind,
    i18n::{Locale, set_current},
    studio::checks::named,
};

fn settings(endpoint: &str) -> AppSettings {
    AppSettings {
        ai_endpoint: endpoint.into(),
        ai_keyless: true,
        ..Default::default()
    }
}
fn draft() -> Draft {
    Draft {
        models: vec!["bad-model".into(), "good-model".into()],
        action: "审阅 SQL".into(),
        instruction: "审查查询".into(),
        question: "统计每个客户的订单数".into(),
        tables: vec!["orders".into()],
        sql: Some("SELECT customer_id, count(*) FROM orders GROUP BY customer_id".into()),
        history: vec![],
    }
}

async fn server(listener: TcpListener) -> Result<Vec<Value>> {
    let mut seen = vec![];
    for _ in 0..2 {
        let (stream, _) = listener.accept().await?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        ensure!(line.starts_with("POST /v1/chat/completions "));
        let mut n = 0;
        loop {
            let mut h = String::new();
            ensure!(reader.read_line(&mut h).await? > 0);
            if h.trim().is_empty() {
                break;
            }
            let h = h.to_ascii_lowercase();
            ensure!(!h.starts_with("authorization:") && !h.starts_with("x-api-key:"));
            if let Some(length) = h.strip_prefix("content-length:") {
                n = length.trim().parse::<usize>()?;
            }
        }
        ensure!(n > 0 && n < 32_768);
        let mut body = vec![0; n];
        reader.read_exact(&mut body).await?;
        let message: Value = serde_json::from_slice(&body)?;
        let (status, reply) = if message["model"] == "bad-model" {
            (
                "503 Service Unavailable",
                "echo-private-authorization-header".to_owned(),
            )
        } else {
            (
                "200 OK",
                serde_json::to_string(&json!({"choices":[{"message":{"content":"good answer"}}]}))?,
            )
        };
        seen.push(message);
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: \
             close\r\nContent-Length: {}\r\n\r\n{reply}",
            reply.len()
        );
        reader.get_mut().write_all(response.as_bytes()).await?;
    }
    Ok(seen)
}

#[tokio::test]
async fn preview_precedes_network_every_message_matches_and_failures_are_independent() -> Result<()>
{
    let db = crate::studio::demo().await?;
    let token = CancellationToken::new();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let endpoint = format!("http://{}/v1", listener.local_addr()?);
    let r = draft().prepare(&db, settings(&endpoint), &token).await?;
    let preview = r.preview();
    assert!(
        preview.contains("统计每个客户")
            && preview.contains("customer_id")
            && preview.contains("外键")
    );
    assert!(
        !preview.contains("待付款")
            && !preview.contains("已支付")
            && !preview.contains("CREATE TABLE")
    );
    assert!(
        timeout(Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );
    let (wire, turn) = timeout(Duration::from_secs(8), async {
        tokio::join!(server(listener), r.send(&token))
    })
    .await?;
    let mut expected = vec![json!({"role":"system","content":r.system})];
    expected.extend(r.messages.iter().map(|m| json!(m)));
    for request in wire? {
        assert_eq!(request["messages"], json!(expected));
        for m in &expected {
            assert!(preview.contains(m["content"].as_str().unwrap()));
        }
    }
    let turn = turn?;
    assert!(turn.answers[0].failed && turn.answers[0].text.contains("503"));
    assert!(!turn.answers[0].text.contains("echo-private"));
    assert_eq!(turn.answers[1].text, "good answer");
    let mut book = Notebook::default();
    book.append(turn);
    assert_eq!(book.room().turns[0].selected, 1);
    let history = book.room().history();
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].content, "good answer");
    book.new_room(Some(0));
    book.choose(0, 0);
    assert!(book.room().history().is_empty());
    book.remove();
    assert_eq!(book.room().history(), history);
    book.remove();
    assert!(book.room().turns.is_empty());
    Ok(())
}

#[tokio::test]
async fn invalid_input_credentials_and_cancellation_are_stopped_locally() -> Result<()> {
    let db = crate::studio::demo().await?;
    let token = CancellationToken::new();
    let config = settings("http://127.0.0.1:9/v1");
    let mut q = draft();
    q.models[0] = "good-model".into();
    assert!(q.prepare(&db, config.clone(), &token).await.is_err());
    let mut q = draft();
    q.question = "q".repeat(64000);
    assert!(q.prepare(&db, config.clone(), &token).await.is_err());
    let mut q = draft();
    q.sql = Some("AUTH local secret".into());
    assert!(q.prepare(&db, config.clone(), &token).await.is_err());
    let mut remote = settings("https://example.org/v1");
    remote.ai_credential_account = Some(ai::account_for("https://example.com/v1")?);
    assert!(draft().prepare(&db, remote.clone(), &token).await.is_err());
    remote.ai_credential_account = Some("api-key".into());
    assert!(draft().prepare(&db, remote, &token).await.is_err());
    let req = draft().prepare(&db, config.clone(), &token).await?;
    token.cancel();
    assert!(req.send(&token).await.is_err());
    assert!(draft().prepare(&db, config, &token).await.is_err());
    Ok(())
}

#[test]
fn pinned_custom_prompts_round_trip_without_storing_history() -> Result<()> {
    let mut actions = Actions::default();
    assert!(actions.save("自由提问", "覆盖").is_err());
    actions.save("新建索引", "根据字段类型和查询设计索引")?;
    actions.pinned.insert("新建索引".into());
    let path = tempfile::tempdir()?;
    let lib = crate::studio::library::Library::for_test(path.path().join("prompts.json"));
    let mut s = lib.load::<Actions>()?;
    s.data = actions;
    lib.save(s)?;
    let saved = lib.load::<Actions>()?.data;
    assert_eq!(saved.names()[0], "新建索引");
    assert_eq!(saved.instruction("新建索引")?, "根据字段类型和查询设计索引");
    Ok(())
}

/// The names are stored in `ai-actions.json`, so a change would lose the pins of the user.
#[test]
fn test_should_keep_the_stored_names_of_the_built_in_actions() {
    assert_eq!(
        BuiltIn::ALL.map(BuiltIn::name),
        [
            "自由提问",
            "审阅 SQL",
            "解释语句",
            "优化查询",
            "排查报错",
            "转换方言",
            "格式化",
            "设计表结构",
            "补充注释",
            "生成样例数据",
        ]
    );
}

#[test]
fn test_should_resolve_every_built_in_action_in_english() -> Result<()> {
    set_current(Locale::EnUs);
    let actions = Actions::default();
    for action in BuiltIn::ALL {
        let name = action.name();
        let instruction = actions.instruction(name)?;
        assert_eq!(instruction, action.instruction());
        assert!(instruction.is_ascii(), "{name} has no English instruction");
        assert!(
            Actions::title(name).is_ascii(),
            "{name} has no English title"
        );
        // A translated title is not an identifier.
        assert!(actions.instruction(Actions::title(name)).is_err());
    }
    set_current(Locale::ZhCn);
    Ok(())
}

#[tokio::test]
#[ignore = "uses a fresh loopback database in scripts/docker-tests.py"]
async fn live_assistant_metadata_excludes_rows_comments_and_defaults() -> Result<()> {
    let uri = std::env::var("TABULA_TEST_STUDIO_URI")?;
    let url = url::Url::parse(&uri)?;
    let db = if url.scheme() == "clickhouse" {
        ensure!(
            url.host_str() == Some("127.0.0.1")
                && url.port().is_some()
                && url.path() == "/tabula_sandbox"
        );
        let db = crate::studio::checks::temporary().await?;
        ensure!(db.driver.list_tables(&db.namespace).await?.is_empty());
        db
    } else {
        crate::studio::checks::scratch("TABULA_TEST_STUDIO_URI").await?
    };
    let create = match db.kind {
        DatabaseKind::Postgres | DatabaseKind::Oracle | DatabaseKind::SqlServer => {
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER, note VARCHAR(64) \
             DEFAULT 'private-default')"
        }
        DatabaseKind::Mysql | DatabaseKind::MariaDb => {
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER, note VARCHAR(64) \
             DEFAULT 'private-default' COMMENT 'private-comment')"
        }
        DatabaseKind::Clickhouse => {
            "CREATE TABLE orders (id Int32, customer_id Int32, note String DEFAULT \
             'private-default' COMMENT 'private-comment') ENGINE=MergeTree ORDER BY id"
        }
        _ => anyhow::bail!("unknown test database"),
    };
    db.driver.execute_sql(&named(&db.kind, create)).await?;
    let result = async {
        if matches!(db.kind, DatabaseKind::Postgres | DatabaseKind::Oracle) {
            db.driver
                .execute_sql(&named(
                    &db.kind,
                    "COMMENT ON COLUMN orders.note IS 'private-comment'",
                ))
                .await?;
        }
        if db.kind == DatabaseKind::SqlServer {
            let design = db.kind.design()?;
            let sql = design
                .comment(
                    "[dbo].[orders]",
                    "dbo.orders",
                    Some("note"),
                    crate::engine::Stored::No,
                    "private-comment",
                )
                .context("SQL Server stores comments with a statement")?;
            db.driver.execute_sql(&sql).await?;
        }
        db.driver
            .execute_sql(&named(
                &db.kind,
                "INSERT INTO orders VALUES (1, 2, 'private-cell')",
            ))
            .await?;
        let req = draft()
            .prepare(
                &db,
                settings("http://127.0.0.1:9/v1"),
                &CancellationToken::new(),
            )
            .await?;
        let text = req.preview();
        ensure!(
            text.contains("\"note\"")
                && text.contains("主键")
                && !text.contains("private-")
                && !text.contains("CREATE TABLE")
        );
        anyhow::Ok(())
    }
    .await;
    db.driver
        .execute_sql(&named(&db.kind, "DROP TABLE orders"))
        .await?;
    result
}

#[tokio::test]
async fn test_should_suggest_comments_from_structure_only() -> Result<()> {
    let db = crate::studio::demo().await?;
    let schema = db.schema("orders").await?;
    let columns = vec![
        schema.columns[0].name.clone(),
        schema.columns[1].name.clone(),
    ];
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let mut config = settings(&format!("http://{}/v1", listener.local_addr()?));
    config.ai_model = "good-model".into();
    let answer = json!({(columns[0].clone()): "编号", "unknown": "忽略"}).to_string();
    let serve = async {
        let (stream, _) = listener.accept().await?;
        let mut reader = BufReader::new(stream);
        let mut length = 0;
        loop {
            let mut line = String::new();
            ensure!(reader.read_line(&mut line).await? > 0);
            if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = n.trim().parse::<usize>()?;
            }
            if line.trim().is_empty() {
                break;
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).await?;
        let reply = json!({"choices":[{"message":{"content":answer}}]}).to_string();
        let head = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            reply.len()
        );
        reader
            .get_mut()
            .write_all((head + &reply).as_bytes())
            .await?;
        Ok::<_, anyhow::Error>(String::from_utf8(body)?)
    };
    let token = CancellationToken::new();
    let (sent, list) = timeout(Duration::from_secs(8), async {
        tokio::join!(
            serve,
            fill::comments(&db.kind, &schema, &columns, &config, &token)
        )
    })
    .await?;
    let sent = sent?;
    assert!(sent.contains(&columns[1]) && !sent.contains("已支付") && !sent.contains("CREATE"));
    assert_eq!(list?, [(columns[0].clone(), "编号".to_owned())]);
    Ok(())
}
