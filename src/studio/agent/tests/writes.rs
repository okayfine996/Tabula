//! Each rule for statements that write, against a real SQLite file.
use super::*;
use crate::studio::agent::Proposal;

/// How the user answers.
#[derive(Clone, Copy)]
struct Answers {
    /// The name that is typed, or `None` to refuse.
    run: Option<&'static str>,
    keep: bool,
    /// Runs in the editor while the confirmation is open.
    meanwhile: Option<&'static str>,
    /// Lowers the level while the confirmation is open.
    lower: bool,
    /// Stops the work instead of deciding about the rows.
    stop: bool,
}

const YES: Answers = Answers {
    run: Some(""),
    keep: true,
    meanwhile: None,
    lower: false,
    stop: false,
};

struct Done {
    end: End,
    steps: Vec<Step>,
    proposals: Vec<Proposal>,
    /// The expected and the actual rows of each question about them.
    settled: Vec<(Option<u64>, u64)>,
    sent: Vec<Value>,
}

const ORDERS: &str = "CREATE TABLE orders(id INTEGER PRIMARY KEY, customer INTEGER, note TEXT);
    INSERT INTO orders(customer) VALUES (1), (2), (2), (3)";

fn write(sql: &str) -> (&'static str, Value) {
    let purpose = "merge the\ncustomers";
    ("run_write", json!({"sql": sql, "purpose": purpose}))
}

/// The model wants all of `writes` in one reply.
async fn answered(shop: &Shop, writes: &[&str], answers: Answers) -> Result<Done> {
    let wanted = writes.iter().map(|sql| write(sql)).collect::<Vec<_>>();
    play_writes(shop, vec![calls(&wanted), answer(&["done"])], answers).await
}

async fn play_writes(shop: &Shop, scripts: Vec<Vec<Play>>, answers: Answers) -> Result<Done> {
    let (address, server) = serve(scripts).await?;
    let level = Dial::new(Level::Write);
    let setting = Setting {
        access: shop.access(),
        brain: Brain::Service(Service::new(
            address.as_str().try_into()?,
            "model".try_into()?,
            None,
        )?),
        level: level.clone(),
        rules: AgentRules::default(),
        preview: false,
        pictures: false,
        skills: Vec::new(),
        plugins: Vec::new(),
        guidance: Default::default(),
        limits: Limits::default(),
    };
    let conversation = Conversation::new(&setting.access)?;
    let (news, mut received) = mpsc::channel(8);
    let question = Question {
        text: "merge them".into(),
        references: Vec::new(),
        files: Vec::new(),
    };
    let stop = CancellationToken::new();
    let work = tokio::spawn(run(conversation, question, setting, news, stop.clone()));
    let (mut steps, mut proposals, mut settled) = (Vec::<Step>::new(), Vec::new(), Vec::new());
    while let Some(news) = received.recv().await {
        match news {
            News::Step(step) => match steps.iter_mut().find(|known| known.id == step.id) {
                Some(known) => *known = step,
                None => steps.push(step),
            },
            News::Write { proposal, answer } => {
                proposals.push(proposal);
                if let Some(sql) = answers.meanwhile {
                    shop.driver.execute_sql(sql).await?;
                }
                if answers.lower {
                    level.set(Level::Read);
                }
                let _ = answer.send(answers.run.map(str::to_owned));
            }
            News::Settle {
                expected,
                affected,
                answer,
                ..
            } => {
                settled.push((expected, affected));
                if answers.stop {
                    stop.cancel();
                } else {
                    let _ = answer.send(answers.keep);
                }
            }
            News::Confirm { .. } => anyhow::bail!("a write has its own confirmation"),
            _ => {}
        }
    }
    let end = work.await?.1;
    let sent = if answers.stop {
        server.abort();
        Vec::new()
    } else {
        sent(server).await?
    };
    Ok(Done {
        end,
        steps,
        proposals,
        settled,
        sent,
    })
}

/// The customers of all orders.
async fn customers(shop: &Shop) -> Result<String> {
    let sql = "SELECT group_concat(customer) FROM (SELECT customer FROM orders ORDER BY id)";
    let sets = shop.driver.execute_sql(sql).await?;
    Ok(sets[0].rows[0][0].display())
}

const MERGE: &str = "UPDATE orders SET customer = 1 WHERE customer = 2";

#[tokio::test]
async fn test_should_write_after_a_confirmation_of_this_statement() -> Result<()> {
    let shop = Shop::open("local", ORDERS).await?;
    let done = answered(&shop, &[MERGE, "DELETE FROM orders WHERE id = 4"], YES).await?;
    assert_eq!(done.end, End::Done);
    assert_eq!(customers(&shop).await?, "1,1,1");
    // One confirmation for each statement, with what the user has to know.
    let [first, second] = done.proposals.as_slice() else {
        anyhow::bail!("{:?}", done.proposals);
    };
    assert_eq!((first.sql.as_str(), first.expected), (MERGE, Some(2)));
    assert_eq!(first.purpose, "merge the customers");
    assert_eq!(
        first.rows.as_deref(),
        Some("SELECT * FROM orders WHERE customer = 2")
    );
    assert!(first.can_roll_back && first.name.is_none());
    assert_eq!(second.expected, Some(1));
    assert!(done.settled.is_empty());
    assert!(done.steps[0].result.contains("实际影响 2 行"));
    assert!(done.steps[0].check.is_some());
    assert!(done.sent[1].to_string().contains("实际影响 1 行"));
    let history = shop.state.search_history("", 9)?;
    assert_eq!(history.len(), 2);
    assert!(history.iter().all(|entry| entry.by_agent));
    assert_eq!((history[1].sql.as_str(), history[1].rows), (MERGE, 2));
    Ok(())
}

#[tokio::test]
async fn test_should_change_nothing_without_a_yes() -> Result<()> {
    let refuse = Answers { run: None, ..YES };
    let lower = Answers { lower: true, ..YES };
    for (answers, text) in [(refuse, "没有允许"), (lower, "当前权限是“只读”")] {
        let shop = Shop::open("local", ORDERS).await?;
        let done = answered(&shop, &[MERGE, "DELETE FROM orders WHERE id = 4"], answers).await?;
        assert_eq!(done.proposals.len(), 1, "{text}");
        assert_eq!(done.steps[0].state, StepState::Refused);
        assert!(done.steps[0].result.contains(text));
        // What comes after it in the same reply does not run.
        assert_eq!(done.steps[1].state, StepState::Refused);
        assert!(done.steps[1].result.contains("前一条写入"));
        assert_eq!(customers(&shop).await?, "1,2,2,3");
        assert!(shop.state.search_history("", 9)?.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn test_should_stop_after_a_write_that_fails() -> Result<()> {
    let shop = Shop::open("local", ORDERS).await?;
    let twice = "INSERT INTO orders(id, customer) VALUES (9, 9), (1, 9)";
    let done = answered(&shop, &[twice, MERGE], YES).await?;
    assert_eq!(done.steps[0].state, StepState::Failed);
    assert!(done.steps[0].result.contains("没有任何改动"));
    assert_eq!(done.steps[1].state, StepState::Refused);
    assert_eq!(done.proposals.len(), 1);
    assert_eq!(customers(&shop).await?, "1,2,2,3");
    Ok(())
}

#[tokio::test]
async fn test_should_let_the_user_decide_about_unexpected_rows() -> Result<()> {
    let more = Some("INSERT INTO orders(customer) VALUES (2)");
    let keep = Answers {
        meanwhile: more,
        ..YES
    };
    let undo = Answers {
        keep: false,
        ..keep
    };
    let stop = Answers { stop: true, ..keep };
    for (answers, state, left) in [
        (keep, StepState::Done, "1,1,1,3,1"),
        (undo, StepState::RolledBack, "1,2,2,3,2"),
        (stop, StepState::RolledBack, "1,2,2,3,2"),
    ] {
        let shop = Shop::open("local", ORDERS).await?;
        let done = answered(&shop, &[MERGE], answers).await?;
        assert_eq!(done.settled, [(Some(2), 3)]);
        assert_eq!(done.steps[0].state, state);
        assert_eq!(customers(&shop).await?, left);
        if answers.stop {
            assert_eq!(done.end, End::Stopped { confirmed: true });
        } else if answers.keep {
            assert!(done.steps[0].result.contains("与预计的 2 行不同"));
        }
    }
    // A number that nobody knew before is shown as unknown and also needs a decision.
    let shop = Shop::open("local", ORDERS).await?;
    let sql = "INSERT INTO orders(id) VALUES (1) ON CONFLICT DO NOTHING";
    let done = answered(&shop, &[sql], YES).await?;
    assert_eq!(done.proposals[0].expected, None);
    assert_eq!(done.settled, [(None, 0)]);
    Ok(())
}

#[tokio::test]
async fn test_should_only_do_large_damage_after_the_name_was_typed() -> Result<()> {
    for (typed, is_gone) in [("", false), ("order", false), ("orders", true)] {
        for sql in ["DROP TABLE orders", "DELETE FROM orders WHERE 1 = 1"] {
            let shop = Shop::open("local", ORDERS).await?;
            let answers = Answers {
                run: Some(typed),
                ..YES
            };
            let done = answered(&shop, &[sql], answers).await?;
            assert_eq!(done.proposals[0].name.as_deref(), Some("orders"));
            let left = customers(&shop).await;
            let is_left = left.is_ok_and(|left| left == "1,2,2,3");
            assert_eq!(!is_left, is_gone, "{sql}: {typed}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn test_should_refuse_a_write_that_the_level_or_the_tool_does_not_allow() -> Result<()> {
    let shop = Shop::open("local", ORDERS).await?;
    // Statements that never run, whatever the user would say.
    let never = ["PRAGMA user_version = 3", "ATTACH 'x' AS y", "SELECT 1"];
    let done = answered(&shop, &never, YES).await?;
    assert!(done.proposals.is_empty());
    assert!(
        done.steps
            .iter()
            .all(|step| step.state == StepState::Failed)
    );
    let scripts = vec![calls(&[write(MERGE)]), answer(&["done"])];
    let outcome = play(&shop, None, scripts, yes, reads).await?;
    assert_eq!(outcome.steps[0].state, StepState::Refused);
    assert_eq!(customers(&shop).await?, "1,2,2,3");
    // The connection for queries still cannot write.
    let session = Session::new(shop.access(), Duration::from_secs(5));
    let open = session.get().await?;
    assert!(open.driver.execute_sql(MERGE).await.is_err());
    Ok(())
}

#[tokio::test]
async fn test_should_write_to_production_only_where_the_user_wants_it() -> Result<()> {
    for (environment, read_only, allowed, can_write) in [
        ("dev", false, false, true),
        ("dev", true, false, false),
        ("dev", true, true, false),
        ("production", false, false, false),
        ("production", false, true, true),
        ("", false, false, false),
        ("", false, true, true),
    ] {
        let mut shop = Shop::open(environment, ORDERS).await?;
        shop.config.read_only = read_only;
        let mut access = shop.access();
        access.set_production(allowed);
        let blocked = access.blocked(Level::Write);
        assert_eq!(blocked.is_none(), can_write, "{environment} {blocked:?}");
        // It is only a choice. No conversation begins with it.
        assert!(access.usual_level() < Level::Write);
    }
    let mut shop = Shop::open("dev", ORDERS).await?;
    shop.config.read_only = true;
    let session = Session::new(shop.access(), Duration::from_secs(5));
    assert!(session.writer().await.is_err());
    Ok(())
}

/// The only database that shares the connection of the editor.
#[tokio::test]
async fn test_should_not_touch_an_open_transaction_of_the_user() -> Result<()> {
    let mut shop = Shop::open("local", ORDERS).await?;
    shop.config = ConnectionConfig::from_uri("memory", "sqlite::memory:")?;
    shop.config.environment = "local".into();
    let logger = shop.state.raw_query_logger("memory");
    shop.driver = engine::open(&shop.config, None, false, logger).await?;
    shop.driver.execute_sql(ORDERS).await?;
    shop.driver
        .execute_sql("BEGIN; DELETE FROM orders WHERE id = 1")
        .await?;
    let done = answered(&shop, &[MERGE], YES).await?;
    assert_eq!(done.steps[0].state, StepState::Failed);
    shop.driver.execute_sql("ROLLBACK").await?;
    assert_eq!(customers(&shop).await?, "1,2,2,3");
    let done = answered(&shop, &[MERGE], YES).await?;
    assert_eq!(done.steps[0].state, StepState::Done);
    assert_eq!(customers(&shop).await?, "1,1,1,3");
    Ok(())
}

#[tokio::test]
async fn test_should_bypass_confirmations_and_still_respect_connection_guards() -> Result<()> {
    for (environment, read_only, allowed, can_bypass) in [
        ("dev", false, false, true),
        ("dev", true, false, false),
        ("dev", true, true, false),
        ("production", false, false, false),
        ("production", false, true, true),
        ("", false, false, false),
    ] {
        let mut shop = Shop::open(environment, ORDERS).await?;
        shop.config.read_only = read_only;
        let mut access = shop.access();
        access.set_production(allowed);
        assert_eq!(
            access.blocked(Level::Bypass).is_none(),
            can_bypass,
            "{environment} read_only={read_only} allowed={allowed}"
        );
        assert!(access.usual_level() < Level::Write);
    }

    let shop = Shop::open("dev", ORDERS).await?;
    let query = ("run_query", json!({"sql": "SELECT COUNT(*) FROM orders"}));
    let scripts = vec![calls(&[query, write(MERGE)]), answer(&["done"])];
    let (address, server) = serve(scripts).await?;
    let setting = Setting {
        access: shop.access(),
        brain: Brain::Service(Service::new(
            address.as_str().try_into()?,
            "model".try_into()?,
            None,
        )?),
        level: Dial::new(Level::Bypass),
        rules: AgentRules {
            structure: Some(Rule::EveryTime),
            plan: Some(Rule::EveryTime),
            query: Some(Rule::EveryTime),
        },
        preview: false,
        pictures: false,
        skills: Vec::new(),
        plugins: Vec::new(),
        guidance: Default::default(),
        limits: Limits::default(),
    };
    let conversation = Conversation::new(&setting.access)?;
    let (news, mut received) = mpsc::channel(8);
    let question = Question {
        text: "count and merge".into(),
        references: Vec::new(),
        files: Vec::new(),
    };
    let stop = CancellationToken::new();
    let work = tokio::spawn(run(conversation, question, setting, news, stop));
    let mut steps = Vec::<Step>::new();
    while let Some(news) = received.recv().await {
        match news {
            News::Step(step) => match steps.iter_mut().find(|known| known.id == step.id) {
                Some(known) => *known = step,
                None => steps.push(step),
            },
            News::Confirm { .. }
            | News::Write { .. }
            | News::Settle { .. }
            | News::Plugin { .. } => {
                anyhow::bail!("bypass mode must not prompt for confirmation: {news:?}");
            }
            _ => {}
        }
    }
    let end = work.await?.1;
    let _ = sent(server).await?;
    assert_eq!(end, End::Done);
    assert_eq!(steps.len(), 2);
    assert!(steps.iter().all(|step| step.state == StepState::Done));
    assert_eq!(customers(&shop).await?, "1,1,1,3");
    Ok(())
}
