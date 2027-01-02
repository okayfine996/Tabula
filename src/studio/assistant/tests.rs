use serde_json::json;
use tokio::time::{Duration, timeout};

use super::*;
use crate::{
    ai::{
        Item, OutboundError,
        testing::{Step, answer, finish, head, reply, serve, text},
    },
    config::{ai::testing::local, connection::DatabaseKind},
    i18n::{Locale, set_current},
    studio::checks::named,
};

fn draft(endpoint: &str) -> Draft {
    Draft {
        model: local("first", endpoint, "good-model"),
        action: "审阅 SQL".into(),
        instruction: "审查查询".into(),
        guidance: Guidance::default(),
        question: "统计每个客户的订单数".into(),
        tables: vec!["orders".into()],
        sql: Some("SELECT customer_id, count(*) FROM orders GROUP BY customer_id".into()),
        history: vec![],
        material: vec![],
    }
}

/// Sends a request and follows it to the end, like the panel does.
async fn follow(request: &Request, token: &CancellationToken) -> Result<Turn> {
    let mut turn = request.turn()?;
    let (updates, mut news) = mpsc::channel::<Update>(EVENT_BUFFER);
    let read = async {
        while let Some(update) = news.recv().await {
            turn.answer.apply(update);
        }
    };
    timeout(Duration::from_secs(8), async {
        tokio::join!(request.send(updates, token), read)
    })
    .await?;
    Ok(turn)
}

#[tokio::test]
async fn test_should_send_exactly_what_the_preview_shows() -> Result<()> {
    let db = crate::studio::demo().await?;
    let token = CancellationToken::new();
    let (address, server) = serve(vec![answer(&["good ", "answer"])]).await?;
    let request = draft(&address).prepare(&db, &token).await?;
    let preview = request.preview();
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
    // The service answers one request, so an earlier one would leave none for this.
    let turn = follow(&request, &token).await?;
    let mut expected = vec![json!({"role":"system","content":request.outbound.system()})];
    expected.extend(request.outbound.items().iter().map(|item| match item {
        Item::User { text, .. } => json!({"role": "user", "content": text}),
        Item::Assistant { text, .. } => json!({"role": "assistant", "content": text}),
        Item::Results(_) => json!(null),
    }));
    let received = server.await??;
    assert_eq!(received[0].body["model"], "good-model");
    assert_eq!(received[0].body["messages"], json!(expected));
    assert!(
        !received[0]
            .headers
            .iter()
            .any(|(name, _)| name == "authorization")
    );
    for message in &expected {
        assert!(preview.contains(message["content"].as_str().context("no content")?));
    }
    assert_eq!(turn.answer.text, "good answer");
    assert_eq!(turn.answer.state, AnswerState::Done(Finish::Complete));
    Ok(())
}

#[tokio::test]
async fn test_should_not_repeat_what_a_failing_service_says() -> Result<()> {
    let db = crate::studio::demo().await?;
    let token = CancellationToken::new();
    let private = "echo-private-authorization-header";
    let (address, server) = serve(vec![reply("503 Service Unavailable", private)]).await?;
    let turn = follow(&draft(&address).prepare(&db, &token).await?, &token).await?;
    server.await??;
    assert!(turn.answer.body().contains("503") && !turn.answer.is_usable());
    assert!(!turn.answer.body().contains("echo-private"));
    Ok(())
}

#[tokio::test]
async fn test_should_keep_what_arrived_when_stopped() -> Result<()> {
    let db = crate::studio::demo().await?;
    let token = CancellationToken::new();
    let (closed, left) = tokio::sync::oneshot::channel();
    let part = vec![head("200 OK"), text("part"), Step::UntilClosed(closed)];
    let (address, server) = serve(vec![part]).await?;
    let request = draft(&address).prepare(&db, &token).await?;
    let mut turn = request.turn()?;
    assert!(turn.answer.is_running());
    let (updates, mut news) = mpsc::channel::<Update>(EVENT_BUFFER);
    let read = async {
        while let Some(update) = news.recv().await {
            turn.answer.apply(update);
            if turn.answer.text == "part" {
                token.cancel();
            }
        }
    };
    timeout(Duration::from_secs(8), async {
        tokio::join!(request.send(updates, &token), read)
    })
    .await?;
    left.await?;
    server.await??;
    assert_eq!(turn.answer.state, AnswerState::Done(Finish::Stopped));
    assert_eq!(turn.answer.text, "part");
    assert!(turn.answer.is_usable() && turn.answer.problem().is_some());
    Ok(())
}

#[tokio::test]
async fn test_should_not_use_refused_or_empty_replies() -> Result<()> {
    let db = crate::studio::demo().await?;
    let token = CancellationToken::new();
    let refused = vec![head("200 OK"), text("```sql"), finish("content_filter")];
    let empty = vec![head("200 OK"), finish("length")];
    let (address, server) = serve(vec![refused, empty]).await?;
    for _ in 0..2 {
        let turn = follow(&draft(&address).prepare(&db, &token).await?, &token).await?;
        assert!(!turn.answer.is_usable() && turn.answer.problem().is_some());
    }
    server.await??;
    Ok(())
}

#[test]
fn test_should_close_an_answer_when_the_task_is_lost() {
    let mut turn = Turn {
        sent: Message {
            role: Role::User,
            content: String::new(),
        },
        answer: Answer::default(),
        structures: Structures::default(),
    };
    turn.answer.apply(Update::Event(Event::Active));
    assert_eq!(turn.answer.state, AnswerState::Thinking);
    let mut started = turn.clone();
    started.answer.apply(Update::Event(Event::Text("x".into())));
    turn.close("lost");
    started.close("lost");
    assert_eq!(turn.answer.state, AnswerState::Failed("lost".into()));
    assert!(started.answer.is_usable() && started.answer.problem().is_some());
}

#[tokio::test]
async fn invalid_input_credentials_and_cancellation_are_stopped_locally() -> Result<()> {
    let db = crate::studio::demo().await?;
    let token = CancellationToken::new();
    let draft = || draft("http://127.0.0.1:9/v1");
    let mut q = draft();
    q.model.model = String::new();
    assert!(q.prepare(&db, &token).await.is_err());
    let mut q = draft();
    q.question = "q".repeat(64000);
    assert!(q.prepare(&db, &token).await.is_err());
    let mut q = draft();
    q.sql = Some("SELECT 1;\nAUTH local secret".into());
    let error = q.prepare(&db, &token).await.err().context("must fail")?;
    assert_eq!(
        error.downcast_ref::<OutboundError>(),
        Some(&OutboundError::Credential {
            part: PartSource::Sql,
            line: 2
        })
    );
    let mut q = draft();
    q.history = vec![Message {
        role: Role::Assistant,
        content: "password = hunter2".into(),
    }];
    let error = q.prepare(&db, &token).await.err().context("must fail")?;
    assert!(error.to_string().contains("对话历史第 1 条"), "{error}");
    let mut remote = draft();
    remote.model.endpoint = "https://example.org/v1".into();
    ::keyring::set_default_credential_builder(::keyring::mock::default_credential_builder());
    let turn = follow(&remote.prepare(&db, &token).await?, &token).await?;
    assert!(turn.answer.body().contains("未找到此服务的密钥"));
    let req = draft().prepare(&db, &token).await?;
    token.cancel();
    let turn = follow(&req, &token).await?;
    assert_eq!(turn.answer.state, AnswerState::Done(Finish::Stopped));
    assert!(draft().prepare(&db, &token).await.is_err());
    Ok(())
}

#[test]
fn pinned_custom_prompts_round_trip_without_storing_history() -> Result<()> {
    let mut actions = Actions::default();
    assert!(actions.replace(None, "自由提问", "覆盖").is_err());
    actions.replace(None, "新建索引", "根据字段类型和查询设计索引")?;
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

#[test]
fn test_should_rename_an_action_without_touching_another() -> Result<()> {
    let mut actions = Actions::default();
    actions.replace(None, "索引", "设计索引")?;
    actions.replace(None, "命名", "检查命名")?;
    actions.pinned.insert("索引".into());
    assert!(actions.replace(None, "命名", "x").is_err());
    assert!(actions.replace(Some("索引"), " 命名 ", "x").is_err());
    assert!(actions.replace(Some("索引"), "新索引", "").is_err());
    assert_eq!(actions.instruction("索引")?, "设计索引");
    actions.replace(Some("索引"), "新索引", "设计新索引")?;
    assert!(!actions.custom.contains_key("索引") && !actions.pinned.contains("索引"));
    assert_eq!(actions.names()[0], "新索引");
    actions.replace(Some("新索引"), "新索引", "再改")?;
    assert_eq!(actions.instruction("新索引")?, "再改");
    assert_eq!(actions.instruction("命名")?, "检查命名");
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
        let req = draft("http://127.0.0.1:9/v1")
            .prepare(&db, &CancellationToken::new())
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
    let suggestions = json!({(columns[0].clone()): "编号", "unknown": "忽略"}).to_string();
    let (address, server) = serve(vec![answer(&[&suggestions])]).await?;
    let profile = local("model", &address, "good-model");
    let token = CancellationToken::new();
    let list = fill::comments(&db.kind, &schema, &columns, &profile, &token).await?;
    let sent = server.await??.remove(0).body.to_string();
    assert!(sent.contains(&columns[1]) && !sent.contains("已支付") && !sent.contains("CREATE"));
    assert_eq!(list, [(columns[0].clone(), "编号".to_owned())]);
    Ok(())
}

/// Goal G2 of the PRD: the time of Tabula itself, from the click to the end of a reply that the
/// service sends at once. Structures are not part of it.
#[tokio::test]
#[ignore = "Measures the time. Run it in a release build"]
async fn test_should_send_a_question_quickly() -> Result<()> {
    let db = crate::studio::demo().await?;
    let token = CancellationToken::new();
    let count = 100;
    let (address, _server) = serve((0..count).map(|_| answer(&["ok"])).collect()).await?;
    let mut times = Vec::new();
    for _ in 0..count {
        let mut draft = draft(&address);
        draft.tables.clear();
        draft.sql = Some(format!("SELECT '{}'", "x".repeat(20_000)));
        let started = Instant::now();
        let turn = follow(&draft.prepare(&db, &token).await?, &token).await?;
        times.push(started.elapsed());
        assert!(turn.answer.is_usable());
    }
    times.sort();
    eprintln!(
        "median {:?}, 95 % {:?}",
        times[count / 2],
        times[count * 95 / 100]
    );
    assert!(times[count * 95 / 100] < Duration::from_millis(300));
    Ok(())
}
