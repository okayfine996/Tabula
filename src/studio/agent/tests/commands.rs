//! Engines without SQL.
use super::*;
use crate::ai::Call;

fn read(kind: &DatabaseKind, name: &str, arguments: Value) -> Result<tools::Request> {
    let call = Call {
        id: "1".into(),
        name: name.into(),
        arguments: arguments.to_string(),
    };
    tools::Request::read(&call, kind)
}

#[test]
fn test_should_offer_the_tools_of_the_engine() -> Result<()> {
    let kind = |uri| anyhow::Ok(ConnectionConfig::from_uri("test", uri)?.kind);
    let (keys, documents) = (kind("redis://localhost")?, kind("mongodb://localhost/a")?);
    let names = |kind| tools::offered(kind).into_iter().map(|tool| tool.name);
    let redis = names(&keys).collect::<Vec<_>>();
    assert_eq!(
        redis,
        [
            "list_databases",
            "list_keys",
            "describe_keys",
            "run_command"
        ]
    );
    let mongo = names(&documents).collect::<Vec<_>>();
    assert_eq!(
        mongo,
        [
            "list_databases",
            "list_collections",
            "describe_collections",
            "explain_query",
            "run_query"
        ]
    );
    // Each tool can be called as it is described.
    for (kind, name, arguments) in [
        (&keys, "list_keys", json!({"pattern": "a*"})),
        (&keys, "describe_keys", json!({"keys": ["a"]})),
        (&keys, "run_command", json!({"command": "GET a"})),
        (
            &documents,
            "describe_collections",
            json!({"collections": ["a"]}),
        ),
        (
            &documents,
            "explain_query",
            json!({"command": "db.a.find({})"}),
        ),
        (
            &documents,
            "run_query",
            json!({"command": "db.a.find({})", "chart": {"kind": "bar", "x": "a", "y": "b"}}),
        ),
    ] {
        read(kind, name, arguments).with_context(|| name.to_owned())?;
    }
    for (kind, name, arguments) in [
        (&keys, "run_command", json!({"command": "DEL a"})),
        (&keys, "run_write", json!({"sql": "DEL a", "purpose": ""})),
        (&keys, "run_query", json!({"sql": "GET a"})),
        (
            &documents,
            "run_query",
            json!({"command": "db.a.deleteMany({})"}),
        ),
        (
            &documents,
            "explain_query",
            json!({"command": "db.a.find({$where: '1'})"}),
        ),
    ] {
        assert!(read(kind, name, arguments).is_err(), "{name}");
    }
    Ok(())
}

/// A whole conversation. The environment names the server, which can be either kind.
#[tokio::test]
#[ignore = "requires a disposable Redis or MongoDB server from scripts/docker-tests.py"]
async fn live_agent_reads_without_sql() -> Result<()> {
    let uri = std::env::var("TABULA_TEST_STUDIO_URI")?;
    let mut config = ConnectionConfig::from_uri("test", &uri)?;
    config.environment = "local".into();
    let is_redis = config.kind.info().name == "Redis";
    let password = url::Url::parse(&uri)?;
    let password = password
        .password()
        .map(|text| zeroize::Zeroizing::new(text.to_owned()));
    let folder = tempfile::tempdir()?;
    let state = AppState::in_folder(folder.path());
    let logger = state.raw_query_logger("test");
    let driver = engine::open(&config, password.clone(), false, logger).await?;
    let (fill, look, read, write) = if is_redis {
        (
            "SET agent:1 \"kept value\"",
            ("describe_keys", json!({"keys": ["agent:1", "gone"]})),
            ("run_command", "GET agent:1"),
            "DEL agent:1",
        )
    } else {
        (
            "db.agent.insertOne({_id: 1, name: 'kept value'})",
            (
                "describe_collections",
                json!({"collections": ["agent", "gone"]}),
            ),
            ("run_query", "db.agent.find({}, {name: 1})"),
            "db.agent.deleteMany({})",
        )
    };
    driver.execute_sql(fill).await?;
    let list = if is_redis {
        "list_keys"
    } else {
        "list_collections"
    };
    let scripts = vec![
        calls(&[
            (list, json!({})),
            look,
            (read.0, json!({"command": write})),
            (read.0, json!({"command": read.1})),
        ]),
        answer(&["done"]),
    ];
    let (address, server) = serve(scripts).await?;
    let setting = Setting {
        access: Access::new(config, password, state, driver.clone()),
        brain: Brain::Service(Service::new(
            address.as_str().try_into()?,
            "model".try_into()?,
            None,
        )?),
        level: Dial::new(Level::Read),
        rules: AgentRules::default(),
        preview: false,
        pictures: false,
        skills: Vec::new(),
        plugins: Vec::new(),
        guidance: Default::default(),
        limits: Limits::default(),
    };
    let conversation = Conversation::new(&setting.access)?;
    let question = Question {
        text: "What is kept?".into(),
        references: Vec::new(),
        files: Vec::new(),
    };
    let (news, received) = mpsc::channel(8);
    let stop = CancellationToken::new();
    let ((_, end), (steps, _, confirmations)) = tokio::join!(
        run(conversation, question, setting, news, stop),
        watch(received, |_| true)
    );
    assert_eq!((end, confirmations), (End::Done, 1));
    let results = steps.iter().map(|step| step.result.as_str());
    let results = results.collect::<Vec<_>>();
    assert!(results[0].contains("agent"), "{results:?}");
    assert!(
        results[1].contains("\"gone\"：当前数据库中没有它"),
        "{results:?}"
    );
    assert!(!results[1].contains("kept value"), "{results:?}");
    assert_eq!(steps[2].state, StepState::Failed);
    assert!(results[3].contains("kept value"), "{results:?}");
    sent(server).await?;
    driver.execute_sql(write).await?;
    Ok(())
}
